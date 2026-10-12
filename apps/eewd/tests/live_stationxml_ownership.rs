use std::{
    collections::VecDeque,
    error::Error,
    fs,
    sync::{Arc, Condvar, Mutex},
};

use eew_capture::{
    CaptureError, CaptureStorage, FilesystemCaptureStorage, verify_capture_directory,
};
use eew_core::{
    AcquisitionContinuityCommand, AcquisitionContinuityCommit, AcquisitionContinuityConsumer,
    AcquisitionContinuityConsumerFailure, AcquisitionContinuityFinalization,
    AcquisitionContinuityInvalidation, AcquisitionContinuityInvalidationCause, Clock,
    FilesystemStationXmlStore, GroundworkPipeline, LiveStationXmlAttemptTransport,
    LiveStationXmlRefreshController, LiveStationXmlRetrievalLimits, LiveStationXmlRetrievalProfile,
    LiveStationXmlTransportKind, ManualClock, StationXmlStoreLimits,
};
use eew_domain::{
    ContentHash, DurationNanos, EndpointId, EvidenceClass, MonotonicTimestamp, ProviderId,
    RawRecordMetadata, RawTransportRecord, RecordIdentity, RecordSequence, ServerReceiptTimestamp,
    SourceIdentity, TransportSessionId, UtcTimestamp,
};
use eew_ingest::{
    BoundedHttpBodyFraming, BoundedHttpsAttempt, BoundedHttpsEvidence, BoundedHttpsFailure,
    BoundedHttpsPhaseTiming, BoundedHttpsPhaseTimings, BoundedHttpsRequest, BoundedHttpsResponse,
    EntityTag, SeedLinkProtocol, StationXmlLimits,
};
use eewd::live_stationxml::{
    LiveStationXmlDaemonConfig, LiveStationXmlDaemonError, LiveStationXmlDaemonOwner,
    LiveStationXmlDispatchFailure, LiveStationXmlProcessingSummary, LiveStationXmlRecordDispatch,
    MAX_LIVE_STATIONXML_NORMALIZATION_QUEUE_CAPACITY,
};
use tempfile::TempDir;

const METADATA_HOST: &str = "metadata.invalid";
const METADATA_TARGET: &str = "/fdsnws/station/1/query?level=response&format=xml&nodata=204";
const METADATA_URL: &str =
    "https://metadata.invalid/fdsnws/station/1/query?level=response&format=xml&nodata=204";
const REQUIRED_SOURCE: &str = "FDSN:XF_DIF01_00_H_H_Z";
const TRANSPORT_SOURCE: &str = "SEEDLINK:XF_DIF01:00_HH?.D";
const MINISEED: &[u8] =
    include_bytes!("../../../tests/fixtures/miniseed-differential/v1/records/v3-int16.mseed");

fn clock() -> Result<ManualClock, Box<dyn Error>> {
    Ok(ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_800_000_000_000_000_000)?),
        MonotonicTimestamp::from_nanos(10),
    ))
}

fn stationxml(sensitivity: &str) -> Vec<u8> {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.2">
  <Source>eewd-injected-fixture</Source>
  <Created>2026-08-26T00:00:00Z</Created>
  <Network code="XF" startDate="2026-01-01T00:00:00Z">
    <Station code="DIF01" startDate="2026-01-01T00:00:00Z">
      <Latitude>34</Latitude><Longitude>-118</Longitude><Elevation>100</Elevation><Site><Name>Fixture</Name></Site>
      <Channel code="HHZ" locationCode="00" startDate="2026-01-01T00:00:00Z">
        <Latitude>34</Latitude><Longitude>-118</Longitude><Elevation>100</Elevation><Depth>0</Depth>
        <Azimuth>0</Azimuth><Dip>-90</Dip><SampleRate>100</SampleRate>
        <Response><InstrumentSensitivity><Value>{sensitivity}</Value><Frequency>1</Frequency><InputUnits><Name>M/S</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits></InstrumentSensitivity></Response>
      </Channel>
    </Station>
  </Network>
</FDSNStationXML>"#
    )
    .into_bytes()
}

fn controller(
    metadata_root: &std::path::Path,
    registry_session: &str,
) -> Result<LiveStationXmlRefreshController, Box<dyn Error>> {
    let stationxml_limits = StationXmlLimits::default();
    let registry = eew_core::LiveStationXmlRegistryConfig::new(
        ProviderId::new("metadata-fixture-provider")?,
        EndpointId::new("https://metadata.invalid")?,
        METADATA_URL,
        vec![SourceIdentity::new(REQUIRED_SOURCE, REQUIRED_SOURCE)?],
        DurationNanos::from_nanos(20),
        DurationNanos::from_nanos(100),
        4,
        stationxml_limits.config().max_document_bytes,
    )?;
    let profile = LiveStationXmlRetrievalProfile::new(
        &registry,
        METADATA_HOST,
        METADATA_TARGET,
        "eewd-injected-stationxml-fixture/1",
        LiveStationXmlRetrievalLimits {
            maximum_header_bytes: 8_192,
            maximum_header_fields: 64,
            connect_timeout_nanos: 1_000_000_000,
            read_write_timeout_nanos: 1_000_000_000,
            request_timeout_nanos: 2_000_000_000,
            total_timeout_nanos: 3_000_000_000,
        },
        stationxml_limits,
    )?;
    let store = FilesystemStationXmlStore::new(
        metadata_root,
        StationXmlStoreLimits::new(stationxml_limits, 8, 64)?,
    )?;
    Ok(LiveStationXmlRefreshController::new(
        registry,
        profile,
        TransportSessionId::new(registry_session)?,
        store,
    )?)
}

#[derive(Clone)]
enum ScriptedAttempt {
    StationXml(String),
    Failure,
}

struct LocalTransport {
    clock: ManualClock,
    attempts: VecDeque<ScriptedAttempt>,
    calls: usize,
}

impl LocalTransport {
    fn new(clock: ManualClock, attempts: impl IntoIterator<Item = ScriptedAttempt>) -> Self {
        Self {
            clock,
            attempts: attempts.into_iter().collect(),
            calls: 0,
        }
    }
}

impl LiveStationXmlAttemptTransport for LocalTransport {
    fn transport_kind(&self) -> LiveStationXmlTransportKind {
        LiveStationXmlTransportKind::InjectedLocalFixture
    }

    fn transport_monotonic_nanos(&self) -> u64 {
        1_000
            + u64::try_from(self.calls)
                .unwrap_or(u64::MAX)
                .saturating_mul(100)
    }

    fn execute(&mut self, request: &BoundedHttpsRequest) -> BoundedHttpsAttempt {
        self.calls = self.calls.saturating_add(1);
        if self.clock.advance(DurationNanos::from_nanos(1)).is_err() {
            return failed_attempt(request);
        }
        match self.attempts.pop_front() {
            Some(ScriptedAttempt::StationXml(sensitivity)) => {
                let response = response(&sensitivity);
                BoundedHttpsAttempt {
                    evidence: complete_evidence(request, &response),
                    result: Ok(response),
                }
            }
            Some(ScriptedAttempt::Failure) | None => failed_attempt(request),
        }
    }
}

struct ForbiddenDirectTransport {
    calls: usize,
}

impl LiveStationXmlAttemptTransport for ForbiddenDirectTransport {
    fn transport_kind(&self) -> LiveStationXmlTransportKind {
        LiveStationXmlTransportKind::BoundedDirectHttps
    }

    fn transport_monotonic_nanos(&self) -> u64 {
        1_000
    }

    fn execute(&mut self, request: &BoundedHttpsRequest) -> BoundedHttpsAttempt {
        self.calls = self.calls.saturating_add(1);
        failed_attempt(request)
    }
}

fn response(sensitivity: &str) -> BoundedHttpsResponse {
    let body = stationxml(sensitivity);
    BoundedHttpsResponse {
        status: 200,
        http_version: "HTTP/1.1",
        framing: BoundedHttpBodyFraming::ContentLength(
            u64::try_from(body.len()).unwrap_or(u64::MAX),
        ),
        entity_tag: EntityTag::parse("W/\"fixture-validator-not-content\""),
        media_type: Some("application/xml; charset=UTF-8".to_owned()),
        content_encoding: None,
        location_header_present: false,
        authentication_challenge_present: false,
        set_cookie_present: false,
        set_cookie_names: Vec::new(),
        upgrade_present: false,
        declared_content_length: Some(u64::try_from(body.len()).unwrap_or(u64::MAX)),
        header_bytes: 100,
        header_fields: 4,
        body,
    }
}

fn phase(start: u64) -> BoundedHttpsPhaseTiming {
    BoundedHttpsPhaseTiming {
        started_monotonic_ns: start,
        completed_monotonic_ns: start + 1,
        duration_monotonic_ns: 1,
    }
}

fn complete_evidence(
    request: &BoundedHttpsRequest,
    response: &BoundedHttpsResponse,
) -> BoundedHttpsEvidence {
    BoundedHttpsEvidence {
        requested_host: request.host.clone(),
        requested_url: request.url.clone(),
        resolved_address_count: 1,
        selected_address_is_first: true,
        connected_peer_matches_selected: true,
        dns_queries: 1,
        address_attempts: 1,
        connections_opened: 1,
        tls_protocol: Some("TLSv1_3".to_owned()),
        tls_cipher_suite: Some("TLS13_AES_256_GCM_SHA384".to_owned()),
        alpn_protocol: Some("http/1.1".to_owned()),
        peer_certificate_sha256: Some("ab".repeat(32)),
        redirects_followed: 0,
        retries: 0,
        proxy_used: false,
        plaintext_fallback: false,
        connection_reused: false,
        http_bytes_received: u64::try_from(response.header_bytes + response.body.len())
            .unwrap_or(u64::MAX),
        phases: BoundedHttpsPhaseTimings {
            dns: Some(phase(1)),
            tcp_connect: Some(phase(2)),
            tls_handshake: Some(phase(3)),
            request_write: Some(phase(4)),
            response_header: Some(phase(5)),
            response_body: Some(phase(6)),
        },
    }
}

fn failed_attempt(request: &BoundedHttpsRequest) -> BoundedHttpsAttempt {
    BoundedHttpsAttempt {
        evidence: BoundedHttpsEvidence {
            requested_host: request.host.clone(),
            requested_url: request.url.clone(),
            resolved_address_count: 0,
            selected_address_is_first: false,
            connected_peer_matches_selected: false,
            dns_queries: 0,
            address_attempts: 0,
            connections_opened: 0,
            tls_protocol: None,
            tls_cipher_suite: None,
            alpn_protocol: None,
            peer_certificate_sha256: None,
            redirects_followed: 0,
            retries: 0,
            proxy_used: false,
            plaintext_fallback: false,
            connection_reused: false,
            http_bytes_received: 0,
            phases: BoundedHttpsPhaseTimings::default(),
        },
        result: Err(BoundedHttpsFailure::new_for_test("fixture_failure")),
    }
}

fn seedlink_frame(sequence: u64) -> Result<Vec<u8>, Box<dyn Error>> {
    let station = b"XF_DIF01";
    let mut frame = Vec::new();
    frame.extend_from_slice(b"SE");
    frame.push(b'3');
    frame.push(b'D');
    frame.extend_from_slice(&u32::try_from(MINISEED.len())?.to_le_bytes());
    frame.extend_from_slice(&sequence.to_le_bytes());
    frame.push(u8::try_from(station.len())?);
    frame.extend_from_slice(station);
    frame.extend_from_slice(MINISEED);
    Ok(frame)
}

fn raw_record(sequence: u64) -> Result<RawTransportRecord, Box<dyn Error>> {
    let identity = RecordIdentity::new(
        ProviderId::new("waveform-fixture-provider")?,
        EndpointId::new("seedlink4+tls://waveform.invalid:18500")?,
        TransportSessionId::new("waveform-fixture-session")?,
        SourceIdentity::new(TRANSPORT_SOURCE, TRANSPORT_SOURCE)?,
        RecordSequence::new(sequence)?,
    );
    Ok(RawTransportRecord::new(
        RawRecordMetadata::new(
            identity,
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(
                1_800_000_000_000_000_000_i64
                    .checked_add(i64::try_from(sequence)?)
                    .ok_or("fixture receipt UTC overflow")?,
            )?),
            MonotonicTimestamp::from_nanos(10_000 + sequence),
            EvidenceClass::ComponentOnly,
        ),
        seedlink_frame(sequence)?,
    )?)
}

async fn capture(
    client: &eew_core::PipelineClient,
    sequence: u64,
) -> Result<eew_capture::CaptureReceipt, Box<dyn Error>> {
    Ok(client.submit(raw_record(sequence)?).await?)
}

struct BlockingReadStorage {
    inner: FilesystemCaptureStorage,
    state: Mutex<BlockingReadState>,
    release: Condvar,
    entered: tokio::sync::Notify,
}

struct BlockingReadState {
    blocking: bool,
    entered: bool,
    released: bool,
}

impl BlockingReadStorage {
    fn new(inner: FilesystemCaptureStorage) -> Self {
        Self {
            inner,
            state: Mutex::new(BlockingReadState {
                blocking: false,
                entered: false,
                released: false,
            }),
            release: Condvar::new(),
            entered: tokio::sync::Notify::new(),
        }
    }

    fn block_reads(&self) -> Result<(), CaptureError> {
        let mut state = self.state.lock().map_err(|_| storage_lock_error())?;
        state.blocking = true;
        state.entered = false;
        state.released = false;
        Ok(())
    }

    async fn wait_until_blocked(&self) -> Result<(), CaptureError> {
        loop {
            let notified = self.entered.notified();
            if self.state.lock().map_err(|_| storage_lock_error())?.entered {
                return Ok(());
            }
            notified.await;
        }
    }

    fn release_reads(&self) -> Result<(), CaptureError> {
        let mut state = self.state.lock().map_err(|_| storage_lock_error())?;
        state.released = true;
        self.release.notify_all();
        Ok(())
    }

    fn maybe_block(&self) -> Result<(), CaptureError> {
        let mut state = self.state.lock().map_err(|_| storage_lock_error())?;
        if state.blocking && !state.released {
            state.entered = true;
            self.entered.notify_waiters();
            while !state.released {
                state = self.release.wait(state).map_err(|_| storage_lock_error())?;
            }
        }
        Ok(())
    }
}

impl CaptureStorage for BlockingReadStorage {
    fn write_immutable(&self, file_name: &str, bytes: &[u8]) -> Result<(), CaptureError> {
        self.inner.write_immutable(file_name, bytes)
    }

    fn read(&self, file_name: &str) -> Result<Vec<u8>, CaptureError> {
        self.maybe_block()?;
        self.inner.read(file_name)
    }

    fn read_optional(&self, file_name: &str) -> Result<Option<Vec<u8>>, CaptureError> {
        self.maybe_block()?;
        self.inner.read_optional(file_name)
    }

    fn list_file_names(&self) -> Result<Vec<String>, CaptureError> {
        self.inner.list_file_names()
    }
}

fn storage_lock_error() -> CaptureError {
    CaptureError::StorageFailure {
        operation: "fixture_storage_lock",
        message: "fixture storage lock is poisoned".to_owned(),
    }
}

#[test]
fn daemon_queue_capacity_is_independently_bounded() {
    assert!(matches!(
        LiveStationXmlDaemonConfig::new(SeedLinkProtocol::V4, 0),
        Err(LiveStationXmlDaemonError::InvalidQueueCapacity { observed: 0, .. })
    ));
    assert!(matches!(
        LiveStationXmlDaemonConfig::new(
            SeedLinkProtocol::V4,
            MAX_LIVE_STATIONXML_NORMALIZATION_QUEUE_CAPACITY + 1,
        ),
        Err(LiveStationXmlDaemonError::InvalidQueueCapacity { .. })
    ));
}

#[tokio::test]
async fn development_views_preserve_queued_pins_and_reject_stale_content()
-> Result<(), Box<dyn Error>> {
    let root = TempDir::new()?;
    let text = include_str!("../../../config/development_capture.example.toml")
        .replace("enabled = false\nid", "enabled = true\nid")
        .replace("network = \"FR\"", "network = \"XF\"")
        .replace("station = \"ABJF\"", "station = \"DIF01\"")
        .replace(
            "protocol = \"v3\"",
            "protocol = \"v4\"\nuser_agent = \"fixture/1\"",
        )
        .replace("00HHZ.D", "00_HHZ.D")
        .replace(
            "[live_stationxml]\nenabled = false",
            r#"[live_stationxml]
enabled = true
[live_stationxml.development]
host = "metadata.invalid"
provider_id = "metadata-fixture-provider"
rights_reference = "authored fixture"
refresh_interval_millis = 10000
stale_after_millis = 20000
maximum_attempts = 3
maximum_document_bytes = 65536
request_timeout_millis = 2000"#,
        );
    let config = eew_core::ValidatedConfig::from_toml_bytes(
        text.as_bytes(),
        &eew_core::ConfigValidationContext::new(None, root.path().to_path_buf()),
    )?;
    let eew_core::ValidatedLiveStationXmlActivation::Development(profile) =
        config.live_stationxml()
    else {
        return Err("metadata missing".into());
    };
    let mut controller = LiveStationXmlRefreshController::new(
        profile.registry().clone(),
        profile.profile().clone(),
        TransportSessionId::new("development-fixture-registry")?,
        FilesystemStationXmlStore::new(root.path().join("metadata"), profile.store_limits())?,
    )?;
    let (views, receiver) = tokio::sync::watch::channel(controller.pinning_view());
    let storage = Arc::new(BlockingReadStorage::new(FilesystemCaptureStorage::new(
        root.path().join("raw"),
    )?));
    let diagnostics = Arc::new(FilesystemCaptureStorage::new(
        root.path().join("normalization"),
    )?);
    let pipeline = GroundworkPipeline::start(storage.clone(), 4, 8192)?;
    let first_receipt = capture(&pipeline.client(), 1).await?;
    let second_receipt = capture(&pipeline.client(), 2).await?;
    let stale_receipt = capture(&pipeline.client(), 3).await?;
    let clock = clock()?;
    let mut transport = LocalTransport::new(
        clock.clone(),
        [
            ScriptedAttempt::StationXml("2".into()),
            ScriptedAttempt::StationXml("3".into()),
            ScriptedAttempt::Failure,
        ],
    );
    let mut owner = LiveStationXmlDaemonOwner::start_development(
        &config,
        receiver,
        storage.clone(),
        diagnostics.clone(),
    )?;
    let first = controller.refresh(
        &mut transport,
        &clock,
        TransportSessionId::new("development-fixture-1")?,
    )?;
    views.send_replace(controller.pinning_view());
    storage.block_reads()?;
    assert!(matches!(
        owner.observe_durable_capture(&first_receipt, &clock)?,
        LiveStationXmlRecordDispatch::Queued { .. }
    ));
    storage.wait_until_blocked().await?;
    clock.advance(DurationNanos::from_nanos(10_000_000_000))?;
    let second = controller.refresh(
        &mut transport,
        &clock,
        TransportSessionId::new("development-fixture-2")?,
    )?;
    views.send_replace(controller.pinning_view());
    assert!(matches!(
        owner.observe_durable_capture(&second_receipt, &clock)?,
        LiveStationXmlRecordDispatch::Queued { .. }
    ));
    clock.advance(DurationNanos::from_nanos(10_000_000_000))?;
    let _failure = controller.refresh(
        &mut transport,
        &clock,
        TransportSessionId::new("development-fixture-3")?,
    )?;
    views.send_replace(controller.pinning_view());
    // A failed refresh never extends the last successful content's lifetime.
    clock.advance(DurationNanos::from_nanos(10_000_000_000))?;
    assert!(matches!(
        owner.observe_durable_capture(&stale_receipt, &clock)?,
        LiveStationXmlRecordDispatch::MetadataUnavailable { .. }
    ));
    storage.release_reads()?;
    let summary = owner.shutdown().await?;
    assert_eq!(summary.normalized_records, 2);
    assert_eq!(summary.metadata_pins_unavailable, 1);
    assert_eq!(summary.diagnostic_persistence_failures, 0);
    for (receipt, hash) in [
        (&first_receipt, first.attempt.admitted_snapshot_sha256),
        (&second_receipt, second.attempt.admitted_snapshot_sha256),
    ] {
        let bytes = diagnostics.read(&format!("{}.normalization.json", receipt.record_id))?;
        let evidence: serde_json::Value = serde_json::from_slice(&bytes)?;
        assert_eq!(
            evidence["processing"]["pin"]["snapshot_sha256"].as_str(),
            hash.as_deref()
        );
        assert_eq!(
            evidence["processing"]["normalization"]["metadata_snapshot_sha256"].as_str(),
            hash.as_deref()
        );
    }
    let _pipeline = pipeline.shutdown().await?;
    assert_eq!(verify_capture_directory(storage.as_ref())?.len(), 3);
    Ok(())
}

#[tokio::test]
async fn production_configuration_stays_disabled_and_preserves_raw_capture()
-> Result<(), Box<dyn Error>> {
    let capture_directory = TempDir::new()?;
    let storage = Arc::new(FilesystemCaptureStorage::new(capture_directory.path())?);
    let pipeline = GroundworkPipeline::start(storage.clone(), 2, 8_192)?;
    let receipt = capture(&pipeline.client(), 1).await?;
    let mut owner = LiveStationXmlDaemonOwner::disabled(2)?;
    let dispatch = owner.observe_durable_capture(&receipt, &clock()?)?;
    assert!(matches!(
        dispatch,
        LiveStationXmlRecordDispatch::MetadataUnavailable {
            failure: LiveStationXmlDispatchFailure::ConfigurationDisabled,
            ..
        }
    ));
    let summary = owner.shutdown().await?;
    assert_eq!(summary.durable_captures_observed, 1);
    assert_eq!(summary.metadata_pins_unavailable, 1);
    assert_eq!(summary.normalized_records, 0);
    let _health = pipeline.shutdown().await?;
    assert_eq!(verify_capture_directory(storage.as_ref())?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn record_keeps_its_pin_when_changed_metadata_activates_while_queued()
-> Result<(), Box<dyn Error>> {
    let capture_directory = TempDir::new()?;
    let metadata_directory = TempDir::new()?;
    let storage = Arc::new(BlockingReadStorage::new(FilesystemCaptureStorage::new(
        capture_directory.path(),
    )?));
    let pipeline = GroundworkPipeline::start(storage.clone(), 4, 8_192)?;
    let receipt = capture(&pipeline.client(), 10).await?;
    let clock = clock()?;
    let mut owner = LiveStationXmlDaemonOwner::start_injected(
        LiveStationXmlDaemonConfig::new(SeedLinkProtocol::V4, 2)?,
        controller(metadata_directory.path(), "registry-session-race")?,
        storage.clone(),
    );
    let mut transport = LocalTransport::new(
        clock.clone(),
        [
            ScriptedAttempt::StationXml("2".to_owned()),
            ScriptedAttempt::StationXml("3".to_owned()),
        ],
    );
    let first = owner.refresh_injected(
        &mut transport,
        &clock,
        TransportSessionId::new("retrieval-race-1")?,
    )?;
    let first_hash = first
        .attempt
        .admitted_snapshot_sha256
        .clone()
        .ok_or("first refresh omitted snapshot hash")?;

    storage.block_reads()?;
    let dispatch = owner.observe_durable_capture(&receipt, &clock)?;
    let LiveStationXmlRecordDispatch::Queued { pin, .. } = dispatch else {
        return Err("durable capture was not queued with a pin".into());
    };
    assert_eq!(pin.snapshot_sha256, first_hash);
    storage.wait_until_blocked().await?;

    clock.advance(DurationNanos::from_nanos(20))?;
    let second = owner.refresh_injected(
        &mut transport,
        &clock,
        TransportSessionId::new("retrieval-race-2")?,
    )?;
    let second_hash = second
        .attempt
        .admitted_snapshot_sha256
        .clone()
        .ok_or("second refresh omitted snapshot hash")?;
    assert_ne!(first_hash, second_hash);
    assert_eq!(
        owner
            .metadata_state(&clock)?
            .active
            .ok_or("changed snapshot did not activate")?
            .snapshot_sha256,
        second_hash
    );

    storage.release_reads()?;
    let summary = owner.shutdown().await?;
    let Some(LiveStationXmlProcessingSummary::Normalized {
        pin, normalization, ..
    }) = summary.last_processing
    else {
        return Err("queued record did not normalize".into());
    };
    assert_eq!(pin.snapshot_sha256, first_hash);
    assert_eq!(normalization.metadata_snapshot_sha256, first_hash);
    assert_ne!(normalization.metadata_snapshot_sha256, second_hash);
    let _health = pipeline.shutdown().await?;
    assert_eq!(verify_capture_directory(storage.as_ref())?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn explicit_rollback_is_forward_only_and_changes_only_future_pins()
-> Result<(), Box<dyn Error>> {
    let capture_directory = TempDir::new()?;
    let metadata_directory = TempDir::new()?;
    let storage = Arc::new(FilesystemCaptureStorage::new(capture_directory.path())?);
    let pipeline = GroundworkPipeline::start(storage.clone(), 4, 8_192)?;
    let clock = clock()?;
    let mut owner = LiveStationXmlDaemonOwner::start_injected(
        LiveStationXmlDaemonConfig::new(SeedLinkProtocol::V4, 2)?,
        controller(metadata_directory.path(), "registry-session-rollback")?,
        storage.clone(),
    );
    let mut transport = LocalTransport::new(
        clock.clone(),
        [
            ScriptedAttempt::StationXml("2".to_owned()),
            ScriptedAttempt::StationXml("3".to_owned()),
        ],
    );
    let first = owner.refresh_injected(
        &mut transport,
        &clock,
        TransportSessionId::new("retrieval-rollback-1")?,
    )?;
    let first_hash = first
        .attempt
        .admitted_snapshot_sha256
        .clone()
        .ok_or("first refresh omitted snapshot hash")?;

    clock.advance(DurationNanos::from_nanos(20))?;
    let second = owner.refresh_injected(
        &mut transport,
        &clock,
        TransportSessionId::new("retrieval-rollback-2")?,
    )?;
    let second_hash = second
        .attempt
        .admitted_snapshot_sha256
        .clone()
        .ok_or("second refresh omitted snapshot hash")?;
    assert_ne!(first_hash, second_hash);
    let active_version = owner
        .metadata_state(&clock)?
        .active
        .ok_or("second snapshot did not activate")?
        .version;

    let (rollback, _receipt) = owner.rollback_injected(
        active_version,
        ContentHash::from_hex(&first_hash)?,
        "fixture rollback after changed response metadata",
        &clock,
    )?;
    assert_eq!(rollback.active_version_before, Some(active_version));
    assert_eq!(rollback.active_version_after, Some(active_version + 1));
    assert_eq!(
        rollback.snapshot_sha256.as_deref(),
        Some(first_hash.as_str())
    );
    assert!(matches!(
        rollback.transition,
        eew_core::LiveStationXmlTransitionOutcome::RolledBack { .. }
    ));

    let receipt = capture(&pipeline.client(), 15).await?;
    let dispatch = owner.observe_durable_capture(&receipt, &clock)?;
    let LiveStationXmlRecordDispatch::Queued { pin, .. } = dispatch else {
        return Err("post-rollback capture was not queued".into());
    };
    assert_eq!(pin.active_version, active_version + 1);
    assert_eq!(pin.snapshot_sha256, first_hash);

    let summary = owner.shutdown().await?;
    let Some(LiveStationXmlProcessingSummary::Normalized {
        pin, normalization, ..
    }) = summary.last_processing
    else {
        return Err("post-rollback capture did not normalize".into());
    };
    assert_eq!(pin.snapshot_sha256, first_hash);
    assert_eq!(normalization.metadata_snapshot_sha256, first_hash);
    assert_ne!(normalization.metadata_snapshot_sha256, second_hash);
    let _health = pipeline.shutdown().await?;
    assert_eq!(verify_capture_directory(storage.as_ref())?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn failed_refresh_then_exact_staleness_never_suppresses_raw_capture()
-> Result<(), Box<dyn Error>> {
    let capture_directory = TempDir::new()?;
    let metadata_directory = TempDir::new()?;
    let storage = Arc::new(FilesystemCaptureStorage::new(capture_directory.path())?);
    let pipeline = GroundworkPipeline::start(storage.clone(), 4, 8_192)?;
    let clock = clock()?;
    let mut owner = LiveStationXmlDaemonOwner::start_injected(
        LiveStationXmlDaemonConfig::new(SeedLinkProtocol::V4, 4)?,
        controller(metadata_directory.path(), "registry-session-stale")?,
        storage.clone(),
    );
    let mut transport = LocalTransport::new(
        clock.clone(),
        [
            ScriptedAttempt::StationXml("2".to_owned()),
            ScriptedAttempt::Failure,
        ],
    );
    let _initial = owner.refresh_injected(
        &mut transport,
        &clock,
        TransportSessionId::new("retrieval-stale-1")?,
    )?;
    let first = capture(&pipeline.client(), 20).await?;
    assert!(matches!(
        owner.observe_durable_capture(&first, &clock)?,
        LiveStationXmlRecordDispatch::Queued { .. }
    ));

    clock.advance(DurationNanos::from_nanos(20))?;
    let failed = owner.refresh_injected(
        &mut transport,
        &clock,
        TransportSessionId::new("retrieval-stale-2")?,
    )?;
    assert!(matches!(
        failed.transition.transition,
        eew_core::LiveStationXmlTransitionOutcome::RefreshFailed { .. }
    ));
    let second = capture(&pipeline.client(), 21).await?;
    assert!(matches!(
        owner.observe_durable_capture(&second, &clock)?,
        LiveStationXmlRecordDispatch::Queued { .. }
    ));

    clock.advance(DurationNanos::from_nanos(79))?;
    let third = capture(&pipeline.client(), 22).await?;
    let stale = owner.observe_durable_capture(&third, &clock)?;
    assert!(matches!(
        stale,
        LiveStationXmlRecordDispatch::MetadataUnavailable {
            unavailable: Some(eew_core::LiveStationXmlPinUnavailable {
                reason: eew_core::LiveStationXmlPinUnavailableReason::Stale,
                ..
            }),
            ..
        }
    ));

    let summary = owner.shutdown().await?;
    assert_eq!(summary.durable_captures_observed, 3);
    assert_eq!(summary.normalization_jobs_queued, 2);
    assert_eq!(summary.normalized_records, 2);
    assert_eq!(summary.metadata_pins_unavailable, 1);
    let _health = pipeline.shutdown().await?;
    assert_eq!(verify_capture_directory(storage.as_ref())?.len(), 3);
    Ok(())
}

#[tokio::test]
async fn normalization_queue_pressure_is_explicit_and_all_raw_captures_remain()
-> Result<(), Box<dyn Error>> {
    let capture_directory = TempDir::new()?;
    let metadata_directory = TempDir::new()?;
    let storage = Arc::new(BlockingReadStorage::new(FilesystemCaptureStorage::new(
        capture_directory.path(),
    )?));
    let pipeline = GroundworkPipeline::start(storage.clone(), 4, 8_192)?;
    let receipts = [
        capture(&pipeline.client(), 30).await?,
        capture(&pipeline.client(), 31).await?,
        capture(&pipeline.client(), 32).await?,
    ];
    let clock = clock()?;
    let mut owner = LiveStationXmlDaemonOwner::start_injected(
        LiveStationXmlDaemonConfig::new(SeedLinkProtocol::V4, 1)?,
        controller(metadata_directory.path(), "registry-session-overload")?,
        storage.clone(),
    );
    let mut transport =
        LocalTransport::new(clock.clone(), [ScriptedAttempt::StationXml("2".to_owned())]);
    let _refresh = owner.refresh_injected(
        &mut transport,
        &clock,
        TransportSessionId::new("retrieval-overload-1")?,
    )?;

    storage.block_reads()?;
    assert!(matches!(
        owner.observe_durable_capture(&receipts[0], &clock)?,
        LiveStationXmlRecordDispatch::Queued { .. }
    ));
    storage.wait_until_blocked().await?;
    assert!(matches!(
        owner.observe_durable_capture(&receipts[1], &clock)?,
        LiveStationXmlRecordDispatch::Queued { .. }
    ));
    assert!(matches!(
        owner.observe_durable_capture(&receipts[2], &clock)?,
        LiveStationXmlRecordDispatch::MetadataUnavailable {
            failure: LiveStationXmlDispatchFailure::QueueFull,
            pinned: Some(_),
            ..
        }
    ));

    storage.release_reads()?;
    let summary = owner.shutdown().await?;
    assert_eq!(summary.durable_captures_observed, 3);
    assert_eq!(summary.metadata_pins_available, 3);
    assert_eq!(summary.normalization_jobs_queued, 2);
    assert_eq!(summary.normalization_queue_full, 1);
    assert_eq!(summary.normalized_records, 2);
    let _health = pipeline.shutdown().await?;
    assert_eq!(verify_capture_directory(storage.as_ref())?.len(), 3);
    Ok(())
}

#[tokio::test]
async fn restart_with_existing_store_is_unavailable_until_fresh_confirmation()
-> Result<(), Box<dyn Error>> {
    let capture_directory = TempDir::new()?;
    let metadata_directory = TempDir::new()?;
    let storage = Arc::new(FilesystemCaptureStorage::new(capture_directory.path())?);
    let pipeline = GroundworkPipeline::start(storage.clone(), 4, 8_192)?;

    let first_clock = clock()?;
    let mut first_owner = LiveStationXmlDaemonOwner::start_injected(
        LiveStationXmlDaemonConfig::new(SeedLinkProtocol::V4, 2)?,
        controller(metadata_directory.path(), "registry-session-before-restart")?,
        storage.clone(),
    );
    let mut first_transport = LocalTransport::new(
        first_clock.clone(),
        [ScriptedAttempt::StationXml("2".to_owned())],
    );
    let _first_refresh = first_owner.refresh_injected(
        &mut first_transport,
        &first_clock,
        TransportSessionId::new("retrieval-before-restart")?,
    )?;
    let _first_summary = first_owner.shutdown().await?;

    let second_clock = clock()?;
    let mut restarted = LiveStationXmlDaemonOwner::start_injected(
        LiveStationXmlDaemonConfig::new(SeedLinkProtocol::V4, 2)?,
        controller(metadata_directory.path(), "registry-session-after-restart")?,
        storage.clone(),
    );
    let before = capture(&pipeline.client(), 40).await?;
    assert!(matches!(
        restarted.observe_durable_capture(&before, &second_clock)?,
        LiveStationXmlRecordDispatch::MetadataUnavailable {
            unavailable: Some(eew_core::LiveStationXmlPinUnavailable {
                reason: eew_core::LiveStationXmlPinUnavailableReason::NoActiveSnapshot,
                ..
            }),
            ..
        }
    ));

    let mut second_transport = LocalTransport::new(
        second_clock.clone(),
        [ScriptedAttempt::StationXml("2".to_owned())],
    );
    let _fresh = restarted.refresh_injected(
        &mut second_transport,
        &second_clock,
        TransportSessionId::new("retrieval-after-restart")?,
    )?;
    let after = capture(&pipeline.client(), 41).await?;
    assert!(matches!(
        restarted.observe_durable_capture(&after, &second_clock)?,
        LiveStationXmlRecordDispatch::Queued { .. }
    ));
    let summary = restarted.shutdown().await?;
    assert_eq!(summary.metadata_pins_unavailable, 1);
    assert_eq!(summary.normalized_records, 1);
    let _health = pipeline.shutdown().await?;
    assert_eq!(verify_capture_directory(storage.as_ref())?.len(), 2);
    Ok(())
}

#[tokio::test]
async fn continuity_barrier_invalidates_active_and_queued_work_before_acknowledgement()
-> Result<(), Box<dyn Error>> {
    station_continuity_barrier(false).await
}

#[tokio::test]
async fn live_motion_worker_keeps_the_metadata_continuity_barrier() -> Result<(), Box<dyn Error>> {
    station_continuity_barrier(true).await
}

async fn station_continuity_barrier(motion: bool) -> Result<(), Box<dyn Error>> {
    let capture_directory = TempDir::new()?;
    let metadata_directory = TempDir::new()?;
    let storage = Arc::new(BlockingReadStorage::new(FilesystemCaptureStorage::new(
        capture_directory.path(),
    )?));
    let pipeline = GroundworkPipeline::start(storage.clone(), 4, 8_192)?;
    let receipts = [
        capture(&pipeline.client(), 50).await?,
        capture(&pipeline.client(), 51).await?,
        capture(&pipeline.client(), 52).await?,
    ];
    let clock = clock()?;
    clock.advance(DurationNanos::from_nanos(20000))?;
    let producer = eew_protocol::ProducerIdentity {
        component: "eewd".to_owned(),
        build: eew_protocol::BuildIdentity {
            build_id: eew_protocol::OpaqueId::new("build_id", "build.fixture")?,
            commit_sha: "0".repeat(40),
            version: "0.1.0".to_owned(),
            target: "test".to_owned(),
            dirty: true,
        },
        configuration_sha256: eew_protocol::Sha256Hex::parse(&"0".repeat(64))?,
    };
    let station = Arc::new(Mutex::new(eewd::development_station::Owner::new(
        producer.clone(),
        Arc::new(clock.clone()),
    )?));
    if motion {
        station
            .lock()
            .map_err(|_| "station lock")?
            .enable_motion("authored.metadata-continuity.motion")?;
    }
    let receiver = station
        .lock()
        .map_err(|_| "station lock")?
        .connect_live_view(
            eew_backend::live_station::view::InputMode::InjectedFixture,
            vec![REQUIRED_SOURCE.to_owned()],
            5_000_000_000,
        )?;
    let mut backend = eew_backend::BackendService::new_with_publication_clock(
        "service.station.fixture",
        "epoch.station.fixture",
        producer,
        eew_protocol::ProtocolTimestamp::from_utc(clock.now()?.utc.utc()),
        eew_protocol::Limits {
            maximum_message_bytes: 16_777_216,
            maximum_snapshot_products: 10_000,
            maximum_delta_changes: 1_024,
            maximum_waveform_viewport_samples: 262_144,
            journal_capacity: 100_000,
            maximum_monitored_sites: 32,
        },
        Arc::new(clock.clone()),
    )?;
    backend.attach_development_live_station(receiver)?;
    let mut owner = LiveStationXmlDaemonOwner::start_injected_with_station_processing(
        LiveStationXmlDaemonConfig::new(SeedLinkProtocol::V4, 2)?,
        controller(metadata_directory.path(), "registry-session-continuity")?,
        storage.clone(),
        Arc::clone(&station),
    );
    let mut transport =
        LocalTransport::new(clock.clone(), [ScriptedAttempt::StationXml("2".to_owned())]);
    let _refresh = owner.refresh_injected(
        &mut transport,
        &clock,
        TransportSessionId::new("retrieval-continuity-1")?,
    )?;
    let metadata_objects_before = fs::read_dir(metadata_directory.path())?.count();

    storage.block_reads()?;
    for (index, receipt) in receipts[..2].iter().enumerate() {
        let command = AcquisitionContinuityCommand::Commit(AcquisitionContinuityCommit::new(
            0,
            receipt.clone(),
            u64::try_from(index + 1)?,
            u64::try_from(index + 10)?,
            clock.now()?,
        )?);
        let acknowledgement = owner.apply(command.clone()).await?;
        assert_eq!(acknowledgement.command, command);
    }
    storage.wait_until_blocked().await?;

    let invalidation = AcquisitionContinuityInvalidation::new(
        AcquisitionContinuityInvalidationCause::SequenceDiscontinuity,
        20,
        21,
        0,
        1,
        Some(receipts[1].record_id.clone()),
        Some(51),
        clock.now()?,
    )?;
    let invalidation_command = AcquisitionContinuityCommand::Invalidate(invalidation.clone());
    let release_storage = Arc::clone(&storage);
    let release = tokio::spawn(async move {
        tokio::task::yield_now().await;
        release_storage.release_reads()
    });
    let acknowledgement = owner.apply(invalidation_command.clone()).await?;
    release.await??;
    assert_eq!(acknowledgement.command, invalidation_command);
    assert_eq!(
        acknowledgement.outcome,
        eew_core::AcquisitionContinuityAcknowledgementOutcome::Applied
    );
    let barrier_summary = owner.summary()?;
    assert_eq!(barrier_summary.current_continuity_generation, 1);
    assert_eq!(barrier_summary.continuity_invalidated_jobs, 2);
    assert_eq!(barrier_summary.normalized_records, 0);
    assert_eq!(
        station
            .lock()
            .map_err(|_| "station lock")?
            .summary()
            .processing
            .records_consumed,
        0
    );
    assert!(barrier_summary.last_dispatch.is_none());
    assert!(matches!(
        barrier_summary.last_processing,
        Some(LiveStationXmlProcessingSummary::Unavailable {
            continuity_generation: 0,
            stage:
                eewd::live_stationxml::LiveStationXmlProcessingFailureStage::ContinuityInvalidated,
            ..
        })
    ));

    let stale = AcquisitionContinuityCommand::Commit(AcquisitionContinuityCommit::new(
        0,
        receipts[2].clone(),
        22,
        23,
        clock.now()?,
    )?);
    assert!(matches!(
        owner.apply(stale).await,
        Err(AcquisitionContinuityConsumerFailure::InvalidGeneration)
    ));

    let current = AcquisitionContinuityCommand::Commit(AcquisitionContinuityCommit::new(
        1,
        receipts[2].clone(),
        24,
        25,
        clock.now()?,
    )?);
    let current_acknowledgement = owner.apply(current.clone()).await?;
    assert_eq!(current_acknowledgement.command, current);

    let summary = owner.shutdown().await?;
    assert_eq!(summary.current_continuity_generation, 1);
    assert_eq!(summary.continuity_invalidations_applied, 1);
    assert_eq!(summary.continuity_invalidated_jobs, 2);
    assert_eq!(summary.normalized_records, 1);
    let station_summary = station.lock().map_err(|_| "station lock")?.summary();
    assert_eq!(station_summary.processing.records_consumed, 1);
    assert!(station_summary.processing.continuity_resets > 0);
    assert_eq!(station_summary.failure_category, None);
    backend
        .poll_development_live_station()?
        .ok_or("missing station worker publication")?;
    let health_product = backend
        .snapshot()
        .products
        .into_iter()
        .find(|p| {
            p.payload_schema_version
                == if motion {
                    eew_backend::live_station::view::MOTION_SCHEMA
                } else {
                    eew_backend::live_station::view::SCHEMA
                }
        })
        .ok_or("missing typed health")?;
    let health: eew_backend::live_station::view::Health =
        serde_json::from_value(health_product.payload)?;
    assert_eq!(health.processing.records_consumed, 1);
    assert_eq!(health.channels.len(), 1);
    assert_eq!(health.channels[0].capture_record_id, receipts[2].record_id);
    assert_eq!(
        health.channels[0].payload_sha256,
        receipts[2].payload_sha256
    );
    assert_eq!(health.channels[0].latitude_degrees, 34.0);
    assert_eq!(health.motion.is_some(), motion);
    if let Some(motion) = health.motion {
        assert_eq!(
            motion.pga_available, 0,
            "single-component fixture has no motion authority"
        );
        assert_eq!(motion.pgv_available, 0);
    }
    assert!(!health.warning_capability);
    assert_eq!(summary.last_invalidation, Some(invalidation));
    assert!(matches!(
        summary.last_processing,
        Some(LiveStationXmlProcessingSummary::Normalized {
            continuity_generation: 1,
            ..
        })
    ));
    assert_eq!(
        fs::read_dir(metadata_directory.path())?.count(),
        metadata_objects_before
    );
    let _health = pipeline.shutdown().await?;
    assert_eq!(verify_capture_directory(storage.as_ref())?.len(), 3);
    Ok(())
}

#[tokio::test]
async fn application_finalization_command_drains_worker_before_acknowledgement()
-> Result<(), Box<dyn Error>> {
    let capture_directory = TempDir::new()?;
    let metadata_directory = TempDir::new()?;
    let storage = Arc::new(FilesystemCaptureStorage::new(capture_directory.path())?);
    let pipeline = GroundworkPipeline::start(storage.clone(), 4, 8_192)?;
    let receipts = [
        capture(&pipeline.client(), 60).await?,
        capture(&pipeline.client(), 61).await?,
    ];
    let clock = clock()?;
    let mut owner = LiveStationXmlDaemonOwner::start_injected(
        LiveStationXmlDaemonConfig::new(SeedLinkProtocol::V4, 2)?,
        controller(metadata_directory.path(), "registry-session-finalization")?,
        storage.clone(),
    );
    let mut transport =
        LocalTransport::new(clock.clone(), [ScriptedAttempt::StationXml("2".to_owned())]);
    let _refresh = owner.refresh_injected(
        &mut transport,
        &clock,
        TransportSessionId::new("retrieval-finalization-1")?,
    )?;
    for (index, receipt) in receipts.iter().enumerate() {
        let command = AcquisitionContinuityCommand::Commit(AcquisitionContinuityCommit::new(
            0,
            receipt.clone(),
            u64::try_from(index + 1)?,
            u64::try_from(index + 10)?,
            clock.now()?,
        )?);
        let acknowledgement = owner.apply(command.clone()).await?;
        assert_eq!(acknowledgement.command, command);
    }
    let finalization = AcquisitionContinuityCommand::Finalize(
        AcquisitionContinuityFinalization::new(0, 2, 0, clock.now()?)?,
    );
    let acknowledgement = owner.apply(finalization.clone()).await?;
    assert_eq!(acknowledgement.command, finalization);
    let summary = owner.summary()?;
    assert_eq!(summary.normalization_jobs_queued, 2);
    assert_eq!(summary.normalization_jobs_processed, 2);
    assert_eq!(summary.normalized_records, 2);
    let shutdown = owner.shutdown().await?;
    assert_eq!(shutdown, summary);
    let _health = pipeline.shutdown().await?;
    assert_eq!(verify_capture_directory(storage.as_ref())?.len(), 2);
    Ok(())
}

#[tokio::test]
async fn daemon_refuses_network_labeled_transport_before_execute() -> Result<(), Box<dyn Error>> {
    let capture_directory = TempDir::new()?;
    let metadata_directory = TempDir::new()?;
    let storage = Arc::new(FilesystemCaptureStorage::new(capture_directory.path())?);
    let clock = clock()?;
    let mut owner = LiveStationXmlDaemonOwner::start_injected(
        LiveStationXmlDaemonConfig::new(SeedLinkProtocol::V4, 1)?,
        controller(metadata_directory.path(), "registry-session-network-lock")?,
        storage,
    );
    let mut transport = ForbiddenDirectTransport { calls: 0 };
    assert!(matches!(
        owner.refresh_injected(
            &mut transport,
            &clock,
            TransportSessionId::new("retrieval-network-lock")?
        ),
        Err(LiveStationXmlDaemonError::ProviderContactForbidden)
    ));
    assert_eq!(transport.calls, 0);
    let _summary = owner.shutdown().await?;
    Ok(())
}
