use std::{collections::VecDeque, error::Error, fs};

use eew_core::{
    Clock, FilesystemStationXmlStore, LiveStationXmlAttemptTransport,
    LiveStationXmlFailureCategory, LiveStationXmlPinOutcome, LiveStationXmlRefreshController,
    LiveStationXmlRefreshError, LiveStationXmlRetrievalAdapterOutcome,
    LiveStationXmlRetrievalLimits, LiveStationXmlRetrievalProfile, LiveStationXmlTransitionOutcome,
    LiveStationXmlTransportKind, ManualClock, STATIONXML_RETRIEVAL_TRANSITION_RECORD_SCHEMA,
    STATIONXML_TRANSITION_RECORD_SCHEMA, StationXmlImmutableWriteDisposition, StationXmlStoreError,
    StationXmlStoreLimits, verify_stationxml_transition_bytes,
};
use eew_domain::{
    ContentHash, DurationNanos, EndpointId, MonotonicTimestamp, ProviderId, ServerReceiptTimestamp,
    SourceIdentity, TransportSessionId, UtcTimestamp,
};
use eew_ingest::{
    BoundedHttpBodyFraming, BoundedHttpsAttempt, BoundedHttpsEvidence, BoundedHttpsFailure,
    BoundedHttpsPhaseTiming, BoundedHttpsPhaseTimings, BoundedHttpsRequest, BoundedHttpsResponse,
    EntityTag, StationXmlLimits, StationXmlSnapshotProvenance, admit_stationxml,
};
use tempfile::TempDir;

const HOST: &str = "metadata.invalid";
const TARGET: &str = "/fdsnws/station/1/query?level=response&format=xml&nodata=204";
const URL: &str =
    "https://metadata.invalid/fdsnws/station/1/query?level=response&format=xml&nodata=204";
const REQUIRED: &str = "FDSN:XF_TEST_00_H_H_Z";

fn stationxml(sensitivity: &str) -> Vec<u8> {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.2">
  <Source>refresh-fixture</Source>
  <Created>2026-08-26T00:00:00Z</Created>
  <Network code="XF" startDate="2026-01-01T00:00:00Z">
    <Station code="TEST" startDate="2026-01-01T00:00:00Z">
      <Latitude>34</Latitude><Longitude>-118</Longitude><Elevation>100</Elevation><Site><Name>Test</Name></Site>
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

fn registry_config(
    retained: usize,
    limits: StationXmlLimits,
) -> Result<eew_core::LiveStationXmlRegistryConfig, Box<dyn Error>> {
    Ok(eew_core::LiveStationXmlRegistryConfig::new(
        ProviderId::new("metadata-provider")?,
        EndpointId::new("https://metadata.invalid")?,
        URL,
        vec![SourceIdentity::new(REQUIRED, REQUIRED)?],
        DurationNanos::from_nanos(20),
        DurationNanos::from_nanos(100),
        retained,
        limits.config().max_document_bytes,
    )?)
}

fn retrieval_limits() -> LiveStationXmlRetrievalLimits {
    LiveStationXmlRetrievalLimits {
        maximum_header_bytes: 8_192,
        maximum_header_fields: 64,
        connect_timeout_nanos: 1_000_000_000,
        read_write_timeout_nanos: 1_000_000_000,
        request_timeout_nanos: 2_000_000_000,
        total_timeout_nanos: 3_000_000_000,
    }
}

fn build_controller(
    maximum_snapshots: usize,
    maximum_transitions: usize,
) -> Result<(TempDir, LiveStationXmlRefreshController, ManualClock), Box<dyn Error>> {
    build_controller_with_charset(maximum_snapshots, maximum_transitions, false)
}

fn build_controller_with_charset(
    maximum_snapshots: usize,
    maximum_transitions: usize,
    repeated_utf8_charset: bool,
) -> Result<(TempDir, LiveStationXmlRefreshController, ManualClock), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let stationxml_limits = StationXmlLimits::default();
    let retained = maximum_snapshots.clamp(1, 3);
    let config = registry_config(retained, stationxml_limits)?;
    let profile = LiveStationXmlRetrievalProfile::new(
        &config,
        HOST,
        TARGET,
        "seismic-code-stationxml-refresh-test/1",
        retrieval_limits(),
        stationxml_limits,
    )?;
    let profile = if repeated_utf8_charset {
        profile.with_repeated_utf8_charset()?
    } else {
        profile
    };
    let store = FilesystemStationXmlStore::new(
        directory.path(),
        StationXmlStoreLimits::new(stationxml_limits, maximum_snapshots, maximum_transitions)?,
    )?;
    let controller = LiveStationXmlRefreshController::new(
        config,
        profile,
        TransportSessionId::new("registry-session-1")?,
        store,
    )?;
    let clock = ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_000)?),
        MonotonicTimestamp::from_nanos(10),
    );
    Ok((directory, controller, clock))
}

#[test]
fn development_repeated_utf8_is_hash_bound_and_does_not_admit_conflicting_encodings()
-> Result<(), Box<dyn Error>> {
    let (_strict_root, strict, _) = build_controller_with_charset(1, 1, false)?;
    let (_development_root, development, _) = build_controller_with_charset(1, 1, true)?;
    assert_ne!(
        strict.profile().profile_identity_sha256(),
        development.profile().profile_identity_sha256()
    );
    for (header, development_accepted) in [
        ("application/xml; charset=utf-8; charset=UTF-8", true),
        ("application/xml; charset=utf-8; charset=latin1", false),
        ("application/xml; charset=utf-8; encoding=utf-8", false),
        ("text/html; charset=utf-8; charset=utf-8", false),
    ] {
        for enabled in [false, true] {
            let (_root, mut controller, clock) = build_controller_with_charset(1, 1, enabled)?;
            let mut response = ResponseTemplate::stationxml("2");
            response.media_type = Some(header.to_owned());
            let mut transport =
                LocalTransport::new(clock.clone(), [ScriptedAttempt::Response(response)]);
            let result = controller.refresh(
                &mut transport,
                &clock,
                TransportSessionId::new("repeated-charset-test")?,
            )?;
            assert_eq!(
                result.snapshot_receipt.is_some(),
                enabled && development_accepted
            );
            assert_eq!(
                result
                    .attempt
                    .response
                    .ok_or("missing response")?
                    .stationxml_media_type_accepted,
                enabled && development_accepted
            );
            controller.store().verify_all()?;
        }
    }
    Ok(())
}

#[derive(Clone)]
struct ResponseTemplate {
    status: u16,
    media_type: Option<String>,
    content_encoding: Option<String>,
    body: Vec<u8>,
    location: bool,
    authentication: bool,
    cookies: Vec<String>,
    upgrade: bool,
    complete_transport: bool,
}

impl ResponseTemplate {
    fn stationxml(sensitivity: &str) -> Self {
        Self {
            status: 200,
            media_type: Some("application/xml; charset=UTF-8".to_owned()),
            content_encoding: None,
            body: stationxml(sensitivity),
            location: false,
            authentication: false,
            cookies: Vec::new(),
            upgrade: false,
            complete_transport: true,
        }
    }

    fn response(&self) -> BoundedHttpsResponse {
        BoundedHttpsResponse {
            status: self.status,
            http_version: "HTTP/1.1",
            framing: BoundedHttpBodyFraming::ContentLength(self.body.len() as u64),
            entity_tag: EntityTag::parse("W/\"origin-validator-not-a-digest\""),
            media_type: self.media_type.clone(),
            content_encoding: self.content_encoding.clone(),
            location_header_present: self.location,
            authentication_challenge_present: self.authentication,
            set_cookie_present: !self.cookies.is_empty(),
            set_cookie_names: self.cookies.clone(),
            upgrade_present: self.upgrade,
            declared_content_length: Some(self.body.len() as u64),
            header_bytes: 100,
            header_fields: 4 + self.cookies.len(),
            body: self.body.clone(),
        }
    }
}

enum ScriptedAttempt {
    Response(ResponseTemplate),
    Failure(&'static str),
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
        1_000 + self.calls as u64 * 100
    }

    fn execute(&mut self, request: &BoundedHttpsRequest) -> BoundedHttpsAttempt {
        self.calls += 1;
        if self.clock.advance(DurationNanos::from_nanos(1)).is_err() {
            return BoundedHttpsAttempt {
                evidence: empty_evidence(request),
                result: Err(BoundedHttpsFailure::new_for_test("evidence")),
            };
        }
        let Some(scripted) = self.attempts.pop_front() else {
            return BoundedHttpsAttempt {
                evidence: empty_evidence(request),
                result: Err(BoundedHttpsFailure::new_for_test("evidence")),
            };
        };
        match scripted {
            ScriptedAttempt::Response(template) => {
                let response = template.response();
                BoundedHttpsAttempt {
                    evidence: if template.complete_transport {
                        complete_evidence(request, &response)
                    } else {
                        empty_evidence(request)
                    },
                    result: Ok(response),
                }
            }
            ScriptedAttempt::Failure(category) => BoundedHttpsAttempt {
                evidence: empty_evidence(request),
                result: Err(BoundedHttpsFailure::new_for_test(category)),
            },
        }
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
        http_bytes_received: (response.header_bytes + response.body.len()) as u64,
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

fn empty_evidence(request: &BoundedHttpsRequest) -> BoundedHttpsEvidence {
    BoundedHttpsEvidence {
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
    }
}

#[test]
fn successful_fixture_is_persisted_before_the_snapshot_becomes_pinnable()
-> Result<(), Box<dyn Error>> {
    let (_directory, mut controller, clock) = build_controller(3, 8)?;
    let mut transport = LocalTransport::new(
        clock.clone(),
        [ScriptedAttempt::Response(ResponseTemplate::stationxml("2"))],
    );
    let result = controller.refresh(
        &mut transport,
        &clock,
        TransportSessionId::new("retrieval-session-1")?,
    )?;
    assert!(matches!(
        result.transition.transition,
        LiveStationXmlTransitionOutcome::Activated { .. }
    ));
    assert_eq!(
        result.attempt.adapter_outcome,
        LiveStationXmlRetrievalAdapterOutcome::RegistryProcessed
    );
    assert_eq!(
        result.attempt.transport_kind,
        LiveStationXmlTransportKind::InjectedLocalFixture
    );
    let snapshot_receipt = result
        .snapshot_receipt
        .as_ref()
        .ok_or_else(|| std::io::Error::other("successful candidate omitted its receipt"))?;
    assert_eq!(
        snapshot_receipt.snapshot_disposition,
        StationXmlImmutableWriteDisposition::Created
    );
    let stored = controller
        .store()
        .load_transition(&result.transition_receipt.transition_file)?;
    assert_eq!(
        stored.record_schema_version(),
        STATIONXML_RETRIEVAL_TRANSITION_RECORD_SCHEMA
    );
    assert_eq!(stored.retrieval_attempt(), Some(&result.attempt));
    assert_eq!(controller.store().verify_all()?.snapshot_count, 1);
    assert!(matches!(
        controller.pin(clock.now()?)?,
        LiveStationXmlPinOutcome::Available(_)
    ));
    let serialized = serde_json::to_string(&result.attempt)?;
    assert!(!serialized.contains(URL));
    assert!(!serialized.contains("origin-validator-not-a-digest"));
    assert!(result.attempt.response.as_ref().is_some_and(|response| {
        response.entity_tag_present && response.entity_tag_header_sha256.is_some()
    }));
    Ok(())
}

#[test]
fn identical_content_uses_the_first_manifest_and_records_new_confirmation_provenance()
-> Result<(), Box<dyn Error>> {
    let (_directory, mut controller, clock) = build_controller(3, 8)?;
    let mut transport = LocalTransport::new(
        clock.clone(),
        [
            ScriptedAttempt::Response(ResponseTemplate::stationxml("2")),
            ScriptedAttempt::Response(ResponseTemplate::stationxml("2")),
        ],
    );
    let first = controller.refresh(
        &mut transport,
        &clock,
        TransportSessionId::new("retrieval-session-1")?,
    )?;
    clock.advance(DurationNanos::from_nanos(20))?;
    let second = controller.refresh(
        &mut transport,
        &clock,
        TransportSessionId::new("retrieval-session-2")?,
    )?;
    assert!(matches!(
        second.transition.transition,
        LiveStationXmlTransitionOutcome::ContentConfirmed
    ));
    assert_eq!(first.transition.active_version_after, Some(1));
    assert_eq!(second.transition.active_version_after, Some(1));
    assert_eq!(
        first.attempt.profile_identity_sha256,
        second.attempt.profile_identity_sha256
    );
    assert_ne!(
        first.attempt.request_identity_sha256,
        second.attempt.request_identity_sha256
    );
    assert!(
        second.attempt.request_deadline_monotonic_nanos
            > first.attempt.request_deadline_monotonic_nanos
    );
    let confirmation_provenance = second
        .transition
        .candidate_provenance
        .as_ref()
        .ok_or_else(|| std::io::Error::other("confirmation omitted provenance"))?;
    assert_eq!(
        confirmation_provenance.metadata_session_id,
        "retrieval-session-2"
    );
    let receipt = second
        .snapshot_receipt
        .ok_or_else(|| std::io::Error::other("confirmation omitted content receipt"))?;
    assert_eq!(
        receipt.snapshot_disposition,
        StationXmlImmutableWriteDisposition::AlreadyPresent
    );
    assert_eq!(
        receipt.manifest_disposition,
        StationXmlImmutableWriteDisposition::AlreadyPresent
    );
    let verified = controller.store().verify_all()?;
    assert_eq!(verified.snapshot_count, 1);
    assert_eq!(verified.transition_count, 2);
    Ok(())
}

#[test]
fn configured_interval_blocks_transport_before_a_second_request() -> Result<(), Box<dyn Error>> {
    let (_directory, mut controller, clock) = build_controller(3, 8)?;
    let mut transport = LocalTransport::new(
        clock.clone(),
        [
            ScriptedAttempt::Response(ResponseTemplate::stationxml("2")),
            ScriptedAttempt::Response(ResponseTemplate::stationxml("3")),
        ],
    );
    let _first = controller.refresh(
        &mut transport,
        &clock,
        TransportSessionId::new("retrieval-session-1")?,
    )?;
    assert!(matches!(
        controller.refresh(
            &mut transport,
            &clock,
            TransportSessionId::new("retrieval-session-too-soon")?,
        ),
        Err(LiveStationXmlRefreshError::RefreshNotDue)
    ));
    assert_eq!(transport.calls, 1);
    assert_eq!(controller.store().verify_all()?.transition_count, 1);
    Ok(())
}

#[test]
fn response_and_admission_failures_are_typed_and_durably_recorded() -> Result<(), Box<dyn Error>> {
    let cases = [
        (
            {
                let mut response = ResponseTemplate::stationxml("2");
                response.status = 204;
                response.body.clear();
                response
            },
            LiveStationXmlFailureCategory::Http,
            LiveStationXmlRetrievalAdapterOutcome::HttpRejected,
        ),
        (
            {
                let mut response = ResponseTemplate::stationxml("2");
                response.status = 404;
                response.body.clear();
                response
            },
            LiveStationXmlFailureCategory::Http,
            LiveStationXmlRetrievalAdapterOutcome::HttpRejected,
        ),
        (
            {
                let mut response = ResponseTemplate::stationxml("2");
                response.status = 302;
                response.location = true;
                response
            },
            LiveStationXmlFailureCategory::Http,
            LiveStationXmlRetrievalAdapterOutcome::HttpRejected,
        ),
        (
            {
                let mut response = ResponseTemplate::stationxml("2");
                response.media_type = Some("text/plain".to_owned());
                response
            },
            LiveStationXmlFailureCategory::MediaType,
            LiveStationXmlRetrievalAdapterOutcome::MediaTypeRejected,
        ),
        (
            {
                let mut response = ResponseTemplate::stationxml("2");
                response.content_encoding = Some("gzip".to_owned());
                response
            },
            LiveStationXmlFailureCategory::Http,
            LiveStationXmlRetrievalAdapterOutcome::HttpRejected,
        ),
        (
            {
                let mut response = ResponseTemplate::stationxml("2");
                response.cookies.push("session".to_owned());
                response
            },
            LiveStationXmlFailureCategory::Http,
            LiveStationXmlRetrievalAdapterOutcome::HttpRejected,
        ),
        (
            {
                let mut response = ResponseTemplate::stationxml("2");
                response.body = b"not XML".to_vec();
                response
            },
            LiveStationXmlFailureCategory::StationXmlAdmission,
            LiveStationXmlRetrievalAdapterOutcome::StationXmlAdmissionRejected,
        ),
        (
            {
                let mut response = ResponseTemplate::stationxml("2");
                response.complete_transport = false;
                response
            },
            LiveStationXmlFailureCategory::Transport,
            LiveStationXmlRetrievalAdapterOutcome::TransportRejected,
        ),
    ];
    for (index, (response, expected_category, expected_outcome)) in cases.into_iter().enumerate() {
        let (_directory, mut controller, clock) = build_controller(3, 8)?;
        let mut transport =
            LocalTransport::new(clock.clone(), [ScriptedAttempt::Response(response)]);
        let result = controller.refresh(
            &mut transport,
            &clock,
            TransportSessionId::new(format!("retrieval-session-{index}"))?,
        )?;
        assert!(matches!(
            result.transition.transition,
            LiveStationXmlTransitionOutcome::RefreshFailed { category }
                if category == expected_category
        ));
        assert_eq!(result.attempt.adapter_outcome, expected_outcome);
        assert_eq!(controller.store().verify_all()?.transition_count, 1);
        assert!(matches!(
            controller.pin(clock.now()?)?,
            LiveStationXmlPinOutcome::Unavailable(_)
        ));
    }
    Ok(())
}

#[test]
fn oversized_fixture_body_is_recorded_without_hashing_or_admission() -> Result<(), Box<dyn Error>> {
    let (_directory, mut controller, clock) = build_controller(3, 8)?;
    let maximum = controller
        .profile()
        .stationxml_limits()
        .config()
        .max_document_bytes;
    let mut response = ResponseTemplate::stationxml("2");
    response.body = vec![b'x'; maximum + 1];
    let mut transport = LocalTransport::new(clock.clone(), [ScriptedAttempt::Response(response)]);
    let result = controller.refresh(
        &mut transport,
        &clock,
        TransportSessionId::new("retrieval-session-oversized")?,
    )?;
    assert!(matches!(
        result.transition.transition,
        LiveStationXmlTransitionOutcome::RefreshFailed {
            category: LiveStationXmlFailureCategory::DocumentBounds
        }
    ));
    assert_eq!(
        result.attempt.adapter_outcome,
        LiveStationXmlRetrievalAdapterOutcome::DocumentBoundsRejected
    );
    let response = result
        .attempt
        .response
        .as_ref()
        .ok_or_else(|| std::io::Error::other("oversized response evidence is absent"))?;
    assert_eq!(response.body_bytes, (maximum + 1) as u64);
    assert!(response.body_sha256.is_none());
    assert_eq!(controller.store().verify_all()?.snapshot_count, 0);
    Ok(())
}

#[test]
fn admitted_candidate_missing_a_required_source_is_stored_but_never_activated()
-> Result<(), Box<dyn Error>> {
    let (_directory, mut controller, clock) = build_controller(3, 8)?;
    let mut response = ResponseTemplate::stationxml("2");
    response.body = String::from_utf8(response.body)?
        .replace("station code=\"TEST\"", "station code=\"MISS\"")
        .replace("Station code=\"TEST\"", "Station code=\"MISS\"")
        .into_bytes();
    let mut transport = LocalTransport::new(clock.clone(), [ScriptedAttempt::Response(response)]);
    let result = controller.refresh(
        &mut transport,
        &clock,
        TransportSessionId::new("retrieval-session-missing-source")?,
    )?;
    assert!(matches!(
        result.transition.transition,
        LiveStationXmlTransitionOutcome::CandidateRejected {
            category: LiveStationXmlFailureCategory::RequiredSourceMissing
        }
    ));
    assert_eq!(
        result.attempt.adapter_outcome,
        LiveStationXmlRetrievalAdapterOutcome::RegistryProcessed
    );
    let receipt = result
        .snapshot_receipt
        .as_ref()
        .ok_or_else(|| std::io::Error::other("rejected admitted candidate was not stored"))?;
    assert!(matches!(
        controller.pin(clock.now()?)?,
        LiveStationXmlPinOutcome::Unavailable(_)
    ));
    assert_eq!(controller.store().verify_all()?.snapshot_count, 1);
    fs::remove_file(controller.store().root().join(&receipt.snapshot_file))?;
    fs::remove_file(controller.store().root().join(&receipt.manifest_file))?;
    assert!(matches!(
        controller.store().verify_all(),
        Err(StationXmlStoreError::TransitionSequence { .. })
    ));
    Ok(())
}

#[test]
fn transport_failure_is_recorded_without_a_response_or_snapshot() -> Result<(), Box<dyn Error>> {
    let (_directory, mut controller, clock) = build_controller(3, 8)?;
    let mut transport = LocalTransport::new(clock.clone(), [ScriptedAttempt::Failure("dns")]);
    let result = controller.refresh(
        &mut transport,
        &clock,
        TransportSessionId::new("retrieval-session-transport-failure")?,
    )?;
    assert!(matches!(
        result.transition.transition,
        LiveStationXmlTransitionOutcome::RefreshFailed {
            category: LiveStationXmlFailureCategory::Transport
        }
    ));
    assert!(result.attempt.response.is_none());
    assert!(result.attempt.transport_failure.is_some());
    assert_eq!(controller.store().verify_all()?.snapshot_count, 0);
    Ok(())
}

#[test]
fn snapshot_storage_failure_records_failure_and_never_activates_candidate()
-> Result<(), Box<dyn Error>> {
    let (_directory, mut controller, clock) = build_controller(1, 8)?;
    let prior_provenance = StationXmlSnapshotProvenance::new(
        ProviderId::new("metadata-provider")?,
        EndpointId::new("https://metadata.invalid")?,
        TransportSessionId::new("preexisting-session")?,
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(900)?),
        URL,
    )?;
    let prior = admit_stationxml(
        &stationxml("9"),
        prior_provenance,
        StationXmlLimits::default(),
    )?;
    controller.store().persist_snapshot(&prior)?;

    let mut transport = LocalTransport::new(
        clock.clone(),
        [ScriptedAttempt::Response(ResponseTemplate::stationxml("2"))],
    );
    let result = controller.refresh(
        &mut transport,
        &clock,
        TransportSessionId::new("retrieval-session-storage-failure")?,
    )?;
    assert!(matches!(
        result.transition.transition,
        LiveStationXmlTransitionOutcome::RefreshFailed {
            category: LiveStationXmlFailureCategory::Storage
        }
    ));
    assert_eq!(
        result.attempt.adapter_outcome,
        LiveStationXmlRetrievalAdapterOutcome::SnapshotStorageRejected
    );
    assert!(result.snapshot_storage_diagnostic.is_some());
    assert!(matches!(
        controller.pin(clock.now()?)?,
        LiveStationXmlPinOutcome::Unavailable(_)
    ));
    let verified = controller.store().verify_all()?;
    assert_eq!(verified.snapshot_count, 1);
    assert_eq!(verified.transition_count, 1);
    Ok(())
}

#[test]
fn transition_persistence_failure_keeps_the_prior_registry_state_visible()
-> Result<(), Box<dyn Error>> {
    let (_directory, mut controller, clock) = build_controller(3, 1)?;
    let mut transport = LocalTransport::new(
        clock.clone(),
        [
            ScriptedAttempt::Response(ResponseTemplate::stationxml("2")),
            ScriptedAttempt::Response(ResponseTemplate::stationxml("3")),
        ],
    );
    let first = controller.refresh(
        &mut transport,
        &clock,
        TransportSessionId::new("retrieval-session-1")?,
    )?;
    let original_hash = first.transition.snapshot_sha256.clone();
    clock.advance(DurationNanos::from_nanos(20))?;
    assert!(matches!(
        controller.refresh(
            &mut transport,
            &clock,
            TransportSessionId::new("retrieval-session-2")?,
        ),
        Err(LiveStationXmlRefreshError::Store(
            StationXmlStoreError::DirectoryLimitExceeded { .. }
        ))
    ));
    let summary = controller.summary(clock.now()?)?;
    assert_eq!(
        summary
            .active
            .as_ref()
            .map(|active| &active.snapshot_sha256),
        original_hash.as_ref()
    );
    assert_eq!(
        summary.active.as_ref().map(|active| active.version),
        Some(1)
    );
    let verified = controller.store().verify_all()?;
    assert_eq!(verified.snapshot_count, 2);
    assert_eq!(verified.transition_count, 1);
    Ok(())
}

#[test]
fn explicit_rollback_can_follow_schema_two_attempts_in_one_verified_chain()
-> Result<(), Box<dyn Error>> {
    let (_directory, mut controller, clock) = build_controller(3, 8)?;
    let mut transport = LocalTransport::new(
        clock.clone(),
        [
            ScriptedAttempt::Response(ResponseTemplate::stationxml("2")),
            ScriptedAttempt::Response(ResponseTemplate::stationxml("3")),
        ],
    );
    let first = controller.refresh(
        &mut transport,
        &clock,
        TransportSessionId::new("retrieval-session-1")?,
    )?;
    clock.advance(DurationNanos::from_nanos(20))?;
    let second = controller.refresh(
        &mut transport,
        &clock,
        TransportSessionId::new("retrieval-session-2")?,
    )?;
    assert_eq!(second.transition.active_version_after, Some(2));
    let target_text = first
        .transition
        .snapshot_sha256
        .as_deref()
        .ok_or_else(|| std::io::Error::other("initial activation omitted its snapshot hash"))?;
    let target = ContentHash::from_hex(target_text)?;
    let (rollback, receipt) =
        controller.rollback(2, target, "local rollback fixture", clock.now()?)?;
    assert!(matches!(
        rollback.transition,
        LiveStationXmlTransitionOutcome::RolledBack { .. }
    ));
    assert_eq!(rollback.active_version_after, Some(3));
    let stored = controller
        .store()
        .load_transition(&receipt.transition_file)?;
    assert_eq!(
        stored.record_schema_version(),
        STATIONXML_TRANSITION_RECORD_SCHEMA
    );
    assert!(stored.retrieval_attempt().is_none());
    assert_eq!(controller.store().verify_all()?.transition_count, 3);
    let pin = controller.pin(clock.now()?)?;
    assert!(matches!(
        pin,
        LiveStationXmlPinOutcome::Available(pin) if pin.snapshot().raw_sha256() == target
    ));
    Ok(())
}

#[test]
fn schema_two_reader_rejects_attempt_transition_tampering() -> Result<(), Box<dyn Error>> {
    let (directory, mut controller, clock) = build_controller(3, 8)?;
    let mut transport = LocalTransport::new(
        clock.clone(),
        [ScriptedAttempt::Response(ResponseTemplate::stationxml("2"))],
    );
    let result = controller.refresh(
        &mut transport,
        &clock,
        TransportSessionId::new("retrieval-session-1")?,
    )?;
    let path = directory
        .path()
        .join(&result.transition_receipt.transition_file);
    let bytes = fs::read(path)?;
    let text = String::from_utf8(bytes)?;
    let admitted = result
        .attempt
        .admitted_snapshot_sha256
        .as_deref()
        .ok_or_else(|| std::io::Error::other("successful attempt omitted admitted hash"))?;
    let needle = format!("\"admitted_snapshot_sha256\":\"{admitted}\"");
    let replacement = format!("\"admitted_snapshot_sha256\":\"{}\"", "00".repeat(32));
    let tampered = text.replacen(&needle, &replacement, 1).into_bytes();
    assert!(matches!(
        verify_stationxml_transition_bytes(&result.transition_receipt.transition_file, &tampered,),
        Err(StationXmlStoreError::RetrievalAttempt { .. })
    ));
    Ok(())
}

#[test]
fn profile_rejects_identity_bound_and_timeout_mismatches() -> Result<(), Box<dyn Error>> {
    let stationxml_limits = StationXmlLimits::default();
    let config = registry_config(2, stationxml_limits)?;
    assert!(matches!(
        LiveStationXmlRetrievalProfile::new(
            &config,
            "different.invalid",
            TARGET,
            "test/1",
            retrieval_limits(),
            stationxml_limits,
        ),
        Err(LiveStationXmlRefreshError::InvalidProfile { .. })
    ));
    let mut invalid = retrieval_limits();
    invalid.total_timeout_nanos = 0;
    assert!(matches!(
        LiveStationXmlRetrievalProfile::new(
            &config,
            HOST,
            TARGET,
            "test/1",
            invalid,
            stationxml_limits,
        ),
        Err(LiveStationXmlRefreshError::InvalidProfile { .. })
    ));
    Ok(())
}
