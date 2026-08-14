use std::{collections::BTreeMap, process, time::Duration};

use eew_capture::CaptureReceipt;
use eew_domain::{
    DomainError, EvidenceClass, RawRecordMetadata, RawTransportRecord, RecordIdentity,
    RecordSequence, TransportSessionId,
};
use eew_ingest::{
    ExactSeedLinkFrame, FrameReadError, MiniSeedLimits, ReconnectDecision, ReconnectSchedule,
    ResumeState, SeedLinkSession, SeedLinkTransportError, SequenceDisposition, SequenceError,
    SequenceTracker, TransportSecurityState, admit_seedlink_waveform, connect_seedlink,
};
use serde::Serialize;
use thiserror::Error;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::watch,
};

use crate::{Clock, ClockError, PipelineClient, PipelineError, ValidatedSeedLinkProvider};

const MAX_CAPTURE_COMMAND_FRAMES: u64 = 4_096;
const MAX_SUMMARY_STREAMS: usize = 256;

/// A validated continuous or bounded acquisition request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SeedLinkCaptureLimit(Option<u64>);

impl SeedLinkCaptureLimit {
    /// Runs until explicit shutdown or the finite reconnect budget is exhausted.
    #[must_use]
    pub const fn continuous() -> Self {
        Self(None)
    }

    /// Runs until exactly this many non-overlap frames are durably captured.
    pub fn frames(maximum: u64) -> Result<Self, AcquisitionError> {
        if !(1..=MAX_CAPTURE_COMMAND_FRAMES).contains(&maximum) {
            return Err(AcquisitionError::InvalidFrameLimit {
                actual: maximum,
                maximum: MAX_CAPTURE_COMMAND_FRAMES,
            });
        }
        Ok(Self(Some(maximum)))
    }

    const fn reached(self, captured: u64) -> bool {
        match self.0 {
            Some(maximum) => captured >= maximum,
            None => false,
        }
    }
}

/// Why a successful acquisition run returned control to its caller.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SeedLinkCaptureTermination {
    /// The configured durable-frame limit was reached.
    FrameLimit,
    /// The caller requested bounded shutdown.
    Shutdown,
}

/// Post-capture waveform admission and age status for one exact raw frame.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum WaveformObservation {
    /// The raw frame was durably captured before strict waveform admission.
    Admitted {
        /// Full decoded FDSN stream identity.
        stream: String,
        /// Age at transport receipt using UTC only.
        data_age_nanos: u64,
        /// Optional miniSEED timing-quality percentage.
        timing_quality_percent: Option<u8>,
    },
    /// Raw capture succeeded, but semantic admission or age computation did not.
    Unavailable {
        /// Stream identity when decoding reached that boundary.
        stream: Option<String>,
        /// Bounded non-payload diagnostic.
        reason: String,
    },
}

/// Bounded observable events from the shared SeedLink-to-capture path.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum SeedLinkCaptureEvent {
    /// A configured connection completed security establishment and negotiation.
    Connected {
        connection_attempt: u64,
        session_id: String,
        security: TransportSecurityState,
        peer_address: Option<String>,
        server_software: String,
        server_version: String,
        server_organization: String,
    },
    /// An exact frame was persisted and read back before waveform admission.
    Captured {
        provider_id: String,
        endpoint_id: String,
        session_id: String,
        configured_subscription: String,
        wire_station_id: Option<String>,
        wire_sequence: u64,
        sequence: SequenceDisposition,
        capture: Box<CaptureReceipt>,
        waveform: WaveformObservation,
    },
    /// A duplicate or reordered overlap was deliberately not submitted again.
    OverlapSkipped {
        session_id: String,
        wire_sequence: u64,
        sequence: SequenceDisposition,
    },
    /// Connection or frame transport failed with a stable category.
    TransportFailure {
        connection_attempt: u64,
        session_id: Option<String>,
        category: &'static str,
        message: String,
    },
    /// The finite reconnect state machine authorized one retry.
    ReconnectScheduled { attempt: u32, delay_millis: u64 },
}

/// Versioned aggregate from one bounded or cancelled capture run.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct SeedLinkCaptureSummary {
    pub schema_version: &'static str,
    pub evidence_class: &'static str,
    pub termination: SeedLinkCaptureTermination,
    pub captured_frames: u64,
    pub skipped_overlaps: u64,
    pub sequence_discontinuities: u64,
    pub sequence_resets: u64,
    pub legacy_v3_wraps: u64,
    pub transport_failures: u64,
    pub reconnects_scheduled: u64,
    pub durable_resume_sequence: Option<u64>,
    pub latest_data_age_nanos_by_stream: BTreeMap<String, u64>,
    pub summary_stream_capacity_exceeded: u64,
    pub experimental: bool,
    pub warning_capability: bool,
    pub qualification: &'static str,
}

impl SeedLinkCaptureSummary {
    fn new() -> Self {
        Self {
            schema_version: "eew.seedlink.capture.summary/1",
            evidence_class: "component_only",
            termination: SeedLinkCaptureTermination::Shutdown,
            captured_frames: 0,
            skipped_overlaps: 0,
            sequence_discontinuities: 0,
            sequence_resets: 0,
            legacy_v3_wraps: 0,
            transport_failures: 0,
            reconnects_scheduled: 0,
            durable_resume_sequence: None,
            latest_data_age_nanos_by_stream: BTreeMap::new(),
            summary_stream_capacity_exceeded: 0,
            experimental: true,
            warning_capability: false,
            qualification: "raw transport capture evidence only; not scientific or operational qualification",
        }
    }
}

/// Shared acquisition, clock, identity, sequence, and persistence failures.
#[derive(Debug, Error)]
pub enum AcquisitionError {
    #[error("bounded capture frame limit must be between 1 and {maximum}, not {actual}")]
    InvalidFrameLimit { actual: u64, maximum: u64 },
    #[error(transparent)]
    Clock(#[from] ClockError),
    #[error(transparent)]
    Domain(#[from] DomainError),
    #[error(transparent)]
    Sequence(#[from] SequenceError),
    #[error(transparent)]
    Transport(#[from] SeedLinkTransportError),
    #[error(transparent)]
    Pipeline(#[from] PipelineError),
    #[error(
        "SeedLink reconnect budget exhausted after {attempts} attempt(s); last failure category: {last_category}: {last_message}"
    )]
    ReconnectExhausted {
        attempts: u32,
        last_category: &'static str,
        last_message: String,
    },
}

enum SessionEnd {
    FrameLimit,
    Shutdown,
    Transport(SeedLinkTransportError),
}

/// Connects the configured provider and persists exact frames through the shared
/// bounded pipeline. The callback must remain non-blocking in continuous mode.
pub async fn run_seedlink_capture<F>(
    profile: &ValidatedSeedLinkProvider,
    pipeline: &PipelineClient,
    clock: &dyn Clock,
    limit: SeedLinkCaptureLimit,
    mut shutdown: watch::Receiver<bool>,
    mut observe: F,
) -> Result<SeedLinkCaptureSummary, AcquisitionError>
where
    F: FnMut(&SeedLinkCaptureEvent),
{
    let mut summary = SeedLinkCaptureSummary::new();
    let mut resume = ResumeState::new(profile.session());
    let mut sequences = SequenceTracker::new(profile.session().protocol(), 1)?;
    let mut reconnect = ReconnectSchedule::new(profile.reconnect());
    let mut connection_attempt = 0_u64;

    loop {
        if shutdown_requested(&shutdown) {
            return Ok(summary);
        }
        connection_attempt = connection_attempt.saturating_add(1);
        let session_id = new_session_id(clock, connection_attempt)?;
        let connection = tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || shutdown_requested(&shutdown) {
                    return Ok(summary);
                }
                continue;
            }
            result = connect_seedlink(profile.session(), &resume) => result,
        };

        let mut session = match connection {
            Ok(session) => {
                observe(&SeedLinkCaptureEvent::Connected {
                    connection_attempt,
                    session_id: session_id.as_str().to_owned(),
                    security: session.security_state(),
                    peer_address: session.peer_address().map(|address| address.to_string()),
                    server_software: session.greeting().software().to_owned(),
                    server_version: session.greeting().version().to_owned(),
                    server_organization: session.greeting().organization().to_owned(),
                });
                session
            }
            Err(error) => {
                let end = record_transport_failure(
                    &mut summary,
                    &mut observe,
                    connection_attempt,
                    None,
                    error,
                );
                schedule_reconnect(
                    &mut reconnect,
                    &mut summary,
                    &mut observe,
                    &mut shutdown,
                    end,
                )
                .await?;
                continue;
            }
        };

        let captured_before = summary.captured_frames;
        let end = capture_session(
            profile,
            pipeline,
            clock,
            limit,
            &session_id,
            &mut session,
            &mut resume,
            &mut sequences,
            &mut summary,
            &mut shutdown,
            &mut observe,
        )
        .await?;
        match end {
            SessionEnd::FrameLimit => {
                summary.termination = SeedLinkCaptureTermination::FrameLimit;
                return Ok(summary);
            }
            SessionEnd::Shutdown => return Ok(summary),
            SessionEnd::Transport(error) => {
                if summary.captured_frames > captured_before {
                    reconnect.record_success();
                }
                let end = record_transport_failure(
                    &mut summary,
                    &mut observe,
                    connection_attempt,
                    Some(session_id.as_str()),
                    error,
                );
                schedule_reconnect(
                    &mut reconnect,
                    &mut summary,
                    &mut observe,
                    &mut shutdown,
                    end,
                )
                .await?;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn capture_session<S, F>(
    profile: &ValidatedSeedLinkProvider,
    pipeline: &PipelineClient,
    clock: &dyn Clock,
    limit: SeedLinkCaptureLimit,
    session_id: &TransportSessionId,
    session: &mut SeedLinkSession<S>,
    resume: &mut ResumeState,
    sequences: &mut SequenceTracker,
    summary: &mut SeedLinkCaptureSummary,
    shutdown: &mut watch::Receiver<bool>,
    observe: &mut F,
) -> Result<SessionEnd, AcquisitionError>
where
    S: AsyncRead + AsyncWrite + Unpin,
    F: FnMut(&SeedLinkCaptureEvent),
{
    let station_id = format!(
        "{}_{}",
        profile.station_key().network(),
        profile.station_key().station()
    );
    loop {
        if limit.reached(summary.captured_frames) {
            return Ok(SessionEnd::FrameLimit);
        }
        let frame = tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || shutdown_requested(shutdown) {
                    return Ok(SessionEnd::Shutdown);
                }
                continue;
            }
            result = session.next_frame() => match result {
                Ok(frame) => frame,
                Err(error) => return Ok(SessionEnd::Transport(error)),
            },
        };
        let tracker_before = sequences.clone();
        let disposition = sequences.observe(&station_id, frame.sequence())?;
        if matches!(
            disposition,
            SequenceDisposition::Duplicate { .. } | SequenceDisposition::Reordered { .. }
        ) {
            summary.skipped_overlaps = summary.skipped_overlaps.saturating_add(1);
            observe(&SeedLinkCaptureEvent::OverlapSkipped {
                session_id: session_id.as_str().to_owned(),
                wire_sequence: frame.sequence(),
                sequence: disposition,
            });
            continue;
        }

        let reading = clock.now()?;
        let identity = RecordIdentity::new(
            profile.provider_id().clone(),
            profile.endpoint_id().clone(),
            session_id.clone(),
            profile.source_identity().clone(),
            RecordSequence::new(frame.sequence())?,
        );
        let record = RawTransportRecord::new(
            RawRecordMetadata::new(
                identity,
                reading.utc,
                reading.monotonic,
                EvidenceClass::ComponentOnly,
            ),
            frame.raw_bytes().to_vec(),
        )?;
        let capture = match pipeline.submit(record).await {
            Ok(receipt) => receipt,
            Err(error) => {
                *sequences = tracker_before;
                return Err(error.into());
            }
        };
        let cursor = sequences
            .highest_seen(&station_id)
            .ok_or(SequenceError::InvalidStationId)?;
        resume.set_cursor(profile.session(), profile.station_key(), cursor)?;
        summary.durable_resume_sequence = Some(cursor);
        summary.captured_frames = summary.captured_frames.saturating_add(1);
        match disposition {
            SequenceDisposition::Discontinuity { .. } => {
                summary.sequence_discontinuities =
                    summary.sequence_discontinuities.saturating_add(1);
            }
            SequenceDisposition::Reset { .. } => {
                summary.sequence_resets = summary.sequence_resets.saturating_add(1);
            }
            SequenceDisposition::LegacyV3Wrap { .. } => {
                summary.legacy_v3_wraps = summary.legacy_v3_wraps.saturating_add(1);
            }
            SequenceDisposition::First { .. } | SequenceDisposition::Contiguous { .. } => {}
            SequenceDisposition::Duplicate { .. } | SequenceDisposition::Reordered { .. } => {}
        }
        let waveform = observe_waveform(profile, &frame, reading.utc, summary);
        observe(&SeedLinkCaptureEvent::Captured {
            provider_id: profile.provider_id().as_str().to_owned(),
            endpoint_id: profile.endpoint_id().as_str().to_owned(),
            session_id: session_id.as_str().to_owned(),
            configured_subscription: profile.source_identity().original().to_owned(),
            wire_station_id: frame.station_id().map(str::to_owned),
            wire_sequence: frame.sequence(),
            sequence: disposition,
            capture: Box::new(capture),
            waveform,
        });
    }
}

fn observe_waveform(
    profile: &ValidatedSeedLinkProvider,
    frame: &ExactSeedLinkFrame,
    receipt: eew_domain::ServerReceiptTimestamp,
    summary: &mut SeedLinkCaptureSummary,
) -> WaveformObservation {
    let admitted = match admit_seedlink_waveform(frame, MiniSeedLimits::default()) {
        Ok(admitted) => admitted,
        Err(error) => {
            return WaveformObservation::Unavailable {
                stream: None,
                reason: error.to_string(),
            };
        }
    };
    let stream = admitted.source().source().canonical().to_owned();
    if admitted.source().network() != profile.station_key().network()
        || admitted.source().station() != profile.station_key().station()
    {
        return WaveformObservation::Unavailable {
            stream: Some(stream),
            reason: "decoded waveform station differs from the configured subscription".to_owned(),
        };
    }
    let age = match receipt.data_age_since(admitted.expected_next_sample_time_utc()) {
        Ok(age) => age.duration().nanos(),
        Err(error) => {
            return WaveformObservation::Unavailable {
                stream: Some(stream),
                reason: error.to_string(),
            };
        }
    };
    if summary
        .latest_data_age_nanos_by_stream
        .contains_key(&stream)
        || summary.latest_data_age_nanos_by_stream.len() < MAX_SUMMARY_STREAMS
    {
        summary
            .latest_data_age_nanos_by_stream
            .insert(stream.clone(), age);
    } else {
        summary.summary_stream_capacity_exceeded =
            summary.summary_stream_capacity_exceeded.saturating_add(1);
    }
    WaveformObservation::Admitted {
        stream,
        data_age_nanos: age,
        timing_quality_percent: admitted.timing_quality().timing_quality_percent,
    }
}

fn record_transport_failure<F>(
    summary: &mut SeedLinkCaptureSummary,
    observe: &mut F,
    connection_attempt: u64,
    session_id: Option<&str>,
    error: SeedLinkTransportError,
) -> SeedLinkTransportError
where
    F: FnMut(&SeedLinkCaptureEvent),
{
    summary.transport_failures = summary.transport_failures.saturating_add(1);
    observe(&SeedLinkCaptureEvent::TransportFailure {
        connection_attempt,
        session_id: session_id.map(str::to_owned),
        category: transport_error_category(&error),
        message: error.to_string(),
    });
    error
}

async fn schedule_reconnect<F>(
    reconnect: &mut ReconnectSchedule,
    summary: &mut SeedLinkCaptureSummary,
    observe: &mut F,
    shutdown: &mut watch::Receiver<bool>,
    error: SeedLinkTransportError,
) -> Result<(), AcquisitionError>
where
    F: FnMut(&SeedLinkCaptureEvent),
{
    match reconnect.after_failure() {
        ReconnectDecision::Retry { attempt, delay } => {
            summary.reconnects_scheduled = summary.reconnects_scheduled.saturating_add(1);
            observe(&SeedLinkCaptureEvent::ReconnectScheduled {
                attempt,
                delay_millis: duration_millis(delay),
            });
            tokio::select! {
                changed = shutdown.changed() => {
                    if changed.is_err() || shutdown_requested(shutdown) {
                        return Ok(());
                    }
                }
                () = tokio::time::sleep(delay) => {}
            }
            Ok(())
        }
        ReconnectDecision::Exhausted { attempts } => Err(AcquisitionError::ReconnectExhausted {
            attempts,
            last_category: transport_error_category(&error),
            last_message: error.to_string(),
        }),
    }
}

fn new_session_id(
    clock: &dyn Clock,
    connection_attempt: u64,
) -> Result<TransportSessionId, AcquisitionError> {
    let reading = clock.now()?;
    Ok(TransportSessionId::new(format!(
        "seedlink-{}-{}-{connection_attempt}",
        process::id(),
        reading.utc.utc().unix_nanos()
    ))?)
}

fn shutdown_requested(shutdown: &watch::Receiver<bool>) -> bool {
    *shutdown.borrow()
}

fn duration_millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn transport_error_category(error: &SeedLinkTransportError) -> &'static str {
    match error {
        SeedLinkTransportError::InvalidConfiguration { .. }
        | SeedLinkTransportError::ResumeConfigurationMismatch => "configuration",
        SeedLinkTransportError::DnsTimeout { .. }
        | SeedLinkTransportError::Dns { .. }
        | SeedLinkTransportError::NoResolvedAddress => "dns",
        SeedLinkTransportError::ConnectTimeout { .. }
        | SeedLinkTransportError::Connect { .. }
        | SeedLinkTransportError::PeerMismatch { .. } => "connect",
        SeedLinkTransportError::TlsConfiguration { .. }
        | SeedLinkTransportError::TlsServerName { .. }
        | SeedLinkTransportError::TlsTimeout { .. }
        | SeedLinkTransportError::TlsHandshake { .. } => "tls",
        SeedLinkTransportError::NegotiationTimeout { .. }
        | SeedLinkTransportError::NegotiationIo { .. }
        | SeedLinkTransportError::ResponseLineTooLong { .. }
        | SeedLinkTransportError::MalformedResponseLine { .. }
        | SeedLinkTransportError::CommandEncoding { .. }
        | SeedLinkTransportError::Protocol { .. }
        | SeedLinkTransportError::ServerRejected { .. } => "negotiation",
        SeedLinkTransportError::Frame(FrameReadError::CleanEof) => "clean_eof",
        SeedLinkTransportError::Frame(FrameReadError::Truncated { .. }) => "truncated_frame",
        SeedLinkTransportError::Frame(FrameReadError::Timeout { .. }) => "frame_timeout",
        SeedLinkTransportError::Frame(FrameReadError::Io { .. }) => "frame_io",
        SeedLinkTransportError::Frame(FrameReadError::Frame(_)) => "malformed_frame",
    }
}

#[cfg(test)]
mod tests {
    use std::{error::Error, io, path::Path, sync::Arc};

    use eew_capture::{FilesystemCaptureStorage, verify_capture_directory};
    use eew_domain::{MonotonicTimestamp, ServerReceiptTimestamp, UtcTimestamp};
    use eew_ingest::{FrameError, SeedLinkProtocol, negotiate_seedlink_stream};
    use miniseed_rs::{EncodingFormat, MseedRecord, NanoTime, Samples, encode};
    use tempfile::TempDir;
    use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream};

    use crate::{
        AppConfig, ConfigValidationContext, GroundworkPipeline, ManualClock, ValidatedConfig,
    };

    use super::*;

    const GREETING_V4: &[u8] =
        b"SeedLink v4.0 (fixture) :: SLPROTO:4.0 SLPROTO:3.1\r\nFixture network\r\n";

    fn validated_config(path: &Path) -> Result<ValidatedConfig, Box<dyn Error>> {
        let path = path.to_string_lossy().replace('\\', "/");
        let raw: AppConfig = toml::from_str(&format!(
            r#"
                schema_version = 1
                [runtime]
                channel_capacity = 4
                [capture]
                max_payload_bytes = 8192
                [capture.data_directory]
                kind = "absolute"
                path = "{path}"
                [provider]
                enabled = true
                id = "fixture-provider"
                live_raw_retention_permitted = true
                retention_basis = "registered synthetic integration fixture"
                [provider.seedlink]
                host = "seedlink.test"
                port = 18500
                protocol = "v4"
                security = "plaintext"
                network = "FR"
                station = "ABJF"
                selectors = ["00_HH?.D"]
                user_agent = "experimental-eew/0.1"
                connection_timeout_ms = 2000
                negotiation_timeout_ms = 2000
                frame_timeout_ms = 2000
                max_v4_payload_bytes = 4096
                max_frame_bytes = 4368
                reconnect_initial_ms = 1
                reconnect_maximum_ms = 2
                reconnect_maximum_attempts = 2
            "#
        ))?;
        Ok(ValidatedConfig::validate(
            raw,
            &ConfigValidationContext::new(None, path.into()),
        )?)
    }

    fn clock() -> Result<ManualClock, Box<dyn Error>> {
        Ok(ManualClock::new(
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_800_000_000_000_000_000)?),
            MonotonicTimestamp::from_nanos(10),
        ))
    }

    fn valid_miniseed_v3() -> Result<Vec<u8>, miniseed_rs::MseedError> {
        encode(
            &MseedRecord::new_v3()
                .with_nslc("FR", "ABJF", "00", "HHZ")
                .with_start_time(NanoTime {
                    year: 2026,
                    day: 226,
                    hour: 1,
                    minute: 2,
                    second: 3,
                    nanosecond: 400_000_000,
                })
                .with_sample_rate(100.0)
                .with_encoding(EncodingFormat::Int32)
                .with_samples(Samples::Int(vec![1, -2, 3, -4])),
        )
    }

    fn v4_frame(sequence: u64, payload: &[u8]) -> Result<Vec<u8>, Box<dyn Error>> {
        let station = b"FR_ABJF";
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"SE");
        bytes.push(b'3');
        bytes.push(b'D');
        bytes.extend_from_slice(&u32::try_from(payload.len())?.to_le_bytes());
        bytes.extend_from_slice(&sequence.to_le_bytes());
        bytes.push(u8::try_from(station.len())?);
        bytes.extend_from_slice(station);
        bytes.extend_from_slice(payload);
        Ok(bytes)
    }

    async fn read_line<S>(stream: &mut S) -> io::Result<String>
    where
        S: AsyncRead + Unpin,
    {
        let mut bytes = Vec::new();
        loop {
            let byte = stream.read_u8().await?;
            bytes.push(byte);
            if bytes.ends_with(b"\r\n") {
                bytes.truncate(bytes.len().saturating_sub(2));
                return String::from_utf8(bytes)
                    .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error));
            }
            if bytes.len() > 8_192 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "test command exceeded bound",
                ));
            }
        }
    }

    async fn mock_v4_server<S>(
        mut stream: S,
        expected_data: String,
        frames: Vec<Vec<u8>>,
    ) -> io::Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let expected = [
            "HELLO",
            "SLPROTO 4.0",
            "USERAGENT experimental-eew/0.1",
            "STATION FR_ABJF",
            "SELECT 00_HH?.D",
            expected_data.as_str(),
            "END",
        ];
        for (index, expected_line) in expected.iter().enumerate() {
            let actual = read_line(&mut stream).await?;
            if actual != *expected_line {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("expected {expected_line}, received {actual}"),
                ));
            }
            if index == 0 {
                stream.write_all(GREETING_V4).await?;
            } else if *expected_line != "END" {
                stream.write_all(b"OK\r\n").await?;
            }
            stream.flush().await?;
        }
        for frame in frames {
            stream.write_all(&frame).await?;
        }
        stream.flush().await
    }

    async fn session(
        profile: &ValidatedSeedLinkProvider,
        resume: &ResumeState,
        expected_data: &str,
        frames: Vec<Vec<u8>>,
    ) -> Result<SeedLinkSession<DuplexStream>, Box<dyn Error>> {
        let (client, server) = tokio::io::duplex(64 * 1024);
        let server_task = tokio::spawn(mock_v4_server(server, expected_data.to_owned(), frames));
        let session = negotiate_seedlink_stream(client, profile.session(), resume).await?;
        server_task.await??;
        Ok(session)
    }

    #[tokio::test]
    async fn configured_frame_is_persisted_read_back_then_age_observed()
    -> Result<(), Box<dyn Error>> {
        let directory = TempDir::new()?;
        let config = validated_config(directory.path())?;
        let profile = config.provider().seedlink().ok_or("provider disabled")?;
        let payload = valid_miniseed_v3()?;
        let exact_frame = v4_frame(10, &payload)?;
        let storage = Arc::new(FilesystemCaptureStorage::new(directory.path())?);
        let pipeline = GroundworkPipeline::start(storage.clone(), 4, 8192)?;
        let client = pipeline.client();
        let mut resume = ResumeState::new(profile.session());
        let mut sequences = SequenceTracker::new(SeedLinkProtocol::V4, 1)?;
        let mut session = session(profile, &resume, "DATA", vec![exact_frame.clone()]).await?;
        let mut summary = SeedLinkCaptureSummary::new();
        let (_shutdown_sender, mut shutdown) = watch::channel(false);
        let session_id = TransportSessionId::new("fixture-session-1")?;
        let mut events = Vec::new();
        let end = capture_session(
            profile,
            &client,
            &clock()?,
            SeedLinkCaptureLimit::frames(1)?,
            &session_id,
            &mut session,
            &mut resume,
            &mut sequences,
            &mut summary,
            &mut shutdown,
            &mut |event| events.push(event.clone()),
        )
        .await?;
        assert!(matches!(end, SessionEnd::FrameLimit));
        let _health = pipeline.shutdown().await?;
        let verified = verify_capture_directory(storage.as_ref())?;
        assert_eq!(verified.len(), 1);
        assert_eq!(verified[0].record().payload(), exact_frame);
        let identity = verified[0].record().metadata().identity();
        assert_eq!(identity.provider().as_str(), "fixture-provider");
        assert_eq!(identity.session().as_str(), "fixture-session-1");
        assert_eq!(identity.sequence().get(), 10);
        assert_eq!(summary.durable_resume_sequence, Some(10));
        assert!(
            summary
                .latest_data_age_nanos_by_stream
                .contains_key("FDSN:FR_ABJF_00_H_H_Z")
        );
        assert!(events.iter().any(|event| matches!(
            event,
            SeedLinkCaptureEvent::Captured {
                waveform: WaveformObservation::Admitted { .. },
                ..
            }
        )));
        Ok(())
    }

    #[tokio::test]
    async fn clean_disconnect_is_explicit_and_does_not_advance_resume() -> Result<(), Box<dyn Error>>
    {
        let directory = TempDir::new()?;
        let config = validated_config(directory.path())?;
        let profile = config.provider().seedlink().ok_or("provider disabled")?;
        let storage = Arc::new(FilesystemCaptureStorage::new(directory.path())?);
        let pipeline = GroundworkPipeline::start(storage, 2, 8192)?;
        let client = pipeline.client();
        let mut resume = ResumeState::new(profile.session());
        let mut sequences = SequenceTracker::new(SeedLinkProtocol::V4, 1)?;
        let mut session = session(profile, &resume, "DATA", Vec::new()).await?;
        let mut summary = SeedLinkCaptureSummary::new();
        let (_shutdown_sender, mut shutdown) = watch::channel(false);
        let mut events = Vec::new();
        let end = capture_session(
            profile,
            &client,
            &clock()?,
            SeedLinkCaptureLimit::frames(1)?,
            &TransportSessionId::new("fixture-disconnect")?,
            &mut session,
            &mut resume,
            &mut sequences,
            &mut summary,
            &mut shutdown,
            &mut |event| events.push(event.clone()),
        )
        .await?;
        assert!(matches!(
            end,
            SessionEnd::Transport(SeedLinkTransportError::Frame(FrameReadError::CleanEof))
        ));
        assert!(resume.is_empty());
        assert_eq!(summary.captured_frames, 0);
        let _health = pipeline.shutdown().await?;
        Ok(())
    }

    #[tokio::test]
    async fn malformed_complete_header_is_a_typed_transport_failure() -> Result<(), Box<dyn Error>>
    {
        let directory = TempDir::new()?;
        let config = validated_config(directory.path())?;
        let profile = config.provider().seedlink().ok_or("provider disabled")?;
        let storage = Arc::new(FilesystemCaptureStorage::new(directory.path())?);
        let pipeline = GroundworkPipeline::start(storage, 2, 8192)?;
        let client = pipeline.client();
        let mut resume = ResumeState::new(profile.session());
        let mut sequences = SequenceTracker::new(SeedLinkProtocol::V4, 1)?;
        let mut malformed = vec![0_u8; 17];
        malformed[..2].copy_from_slice(b"SE");
        malformed[2] = b'?';
        malformed[3] = b'D';
        let mut session = session(profile, &resume, "DATA", vec![malformed]).await?;
        let mut summary = SeedLinkCaptureSummary::new();
        let (_shutdown_sender, mut shutdown) = watch::channel(false);
        let end = capture_session(
            profile,
            &client,
            &clock()?,
            SeedLinkCaptureLimit::frames(1)?,
            &TransportSessionId::new("fixture-malformed")?,
            &mut session,
            &mut resume,
            &mut sequences,
            &mut summary,
            &mut shutdown,
            &mut |_| {},
        )
        .await?;
        let SessionEnd::Transport(error) = end else {
            return Err("malformed frame did not return a transport failure".into());
        };
        assert_eq!(transport_error_category(&error), "malformed_frame");
        assert!(matches!(
            error,
            SeedLinkTransportError::Frame(FrameReadError::Frame(FrameError::InvalidV4Code { .. }))
        ));
        assert_eq!(summary.captured_frames, 0);
        let _health = pipeline.shutdown().await?;
        Ok(())
    }

    #[tokio::test]
    async fn sequence_reset_zero_is_durably_captured_and_resumed() -> Result<(), Box<dyn Error>> {
        let directory = TempDir::new()?;
        let config = validated_config(directory.path())?;
        let profile = config.provider().seedlink().ok_or("provider disabled")?;
        let payload = valid_miniseed_v3()?;
        let storage = Arc::new(FilesystemCaptureStorage::new(directory.path())?);
        let pipeline = GroundworkPipeline::start(storage.clone(), 4, 8192)?;
        let client = pipeline.client();
        let mut resume = ResumeState::new(profile.session());
        let mut sequences = SequenceTracker::new(SeedLinkProtocol::V4, 1)?;
        let mut session = session(
            profile,
            &resume,
            "DATA",
            vec![v4_frame(10, &payload)?, v4_frame(0, &payload)?],
        )
        .await?;
        let mut summary = SeedLinkCaptureSummary::new();
        let (_shutdown_sender, mut shutdown) = watch::channel(false);
        let end = capture_session(
            profile,
            &client,
            &clock()?,
            SeedLinkCaptureLimit::frames(2)?,
            &TransportSessionId::new("fixture-reset")?,
            &mut session,
            &mut resume,
            &mut sequences,
            &mut summary,
            &mut shutdown,
            &mut |_| {},
        )
        .await?;
        assert!(matches!(end, SessionEnd::FrameLimit));
        assert_eq!(summary.sequence_resets, 1);
        assert_eq!(summary.durable_resume_sequence, Some(0));
        let _health = pipeline.shutdown().await?;
        let verified = verify_capture_directory(storage.as_ref())?;
        assert_eq!(verified.len(), 2);
        assert!(
            verified
                .iter()
                .any(|capture| { capture.record().metadata().identity().sequence().get() == 0 })
        );
        Ok(())
    }

    #[tokio::test]
    async fn resume_repetition_is_explicitly_skipped_without_duplicate_capture()
    -> Result<(), Box<dyn Error>> {
        let directory = TempDir::new()?;
        let config = validated_config(directory.path())?;
        let profile = config.provider().seedlink().ok_or("provider disabled")?;
        let payload = valid_miniseed_v3()?;
        let storage = Arc::new(FilesystemCaptureStorage::new(directory.path())?);
        let pipeline = GroundworkPipeline::start(storage.clone(), 4, 8192)?;
        let client = pipeline.client();
        let mut resume = ResumeState::new(profile.session());
        let mut sequences = SequenceTracker::new(SeedLinkProtocol::V4, 1)?;
        let mut summary = SeedLinkCaptureSummary::new();
        let (_shutdown_sender, mut shutdown) = watch::channel(false);
        let mut events = Vec::new();

        let mut first = session(profile, &resume, "DATA", vec![v4_frame(10, &payload)?]).await?;
        let first_end = capture_session(
            profile,
            &client,
            &clock()?,
            SeedLinkCaptureLimit::continuous(),
            &TransportSessionId::new("fixture-resume-1")?,
            &mut first,
            &mut resume,
            &mut sequences,
            &mut summary,
            &mut shutdown,
            &mut |event| events.push(event.clone()),
        )
        .await?;
        assert!(matches!(first_end, SessionEnd::Transport(_)));
        assert_eq!(resume.cursor(profile.station_key()), Some(10));

        let mut second = session(
            profile,
            &resume,
            "DATA 10",
            vec![v4_frame(10, &payload)?, v4_frame(11, &payload)?],
        )
        .await?;
        let second_end = capture_session(
            profile,
            &client,
            &clock()?,
            SeedLinkCaptureLimit::frames(2)?,
            &TransportSessionId::new("fixture-resume-2")?,
            &mut second,
            &mut resume,
            &mut sequences,
            &mut summary,
            &mut shutdown,
            &mut |event| events.push(event.clone()),
        )
        .await?;
        assert!(matches!(second_end, SessionEnd::FrameLimit));
        assert_eq!(summary.captured_frames, 2);
        assert_eq!(summary.skipped_overlaps, 1);
        assert_eq!(resume.cursor(profile.station_key()), Some(11));
        assert!(events.iter().any(|event| matches!(
            event,
            SeedLinkCaptureEvent::OverlapSkipped {
                wire_sequence: 10,
                ..
            }
        )));
        let _health = pipeline.shutdown().await?;
        assert_eq!(verify_capture_directory(storage.as_ref())?.len(), 2);
        Ok(())
    }
}
