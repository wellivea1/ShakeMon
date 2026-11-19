use std::{
    error::Error,
    sync::{Arc, Mutex, mpsc as synchronous},
    time::Duration,
};

use eew_capture::{CaptureWriter, FilesystemCaptureStorage};
use eew_core::{
    Clock, InputPersistence, ManualClock, PipelineError, PreparedRawInput,
    SeedLinkIngressConnection,
};
use eew_domain::{
    DurationNanos, EndpointId, EvidenceClass, MonotonicTimestamp, ProviderId, RawRecordMetadata,
    RawTransportRecord, RecordIdentity, RecordSequence, ServerReceiptTimestamp, SourceIdentity,
    TransportSessionId, UtcTimestamp,
};
use eew_ingest::{
    FrameLimits, SeedLinkEndpoint, SeedLinkProtocol, SeedLinkSessionConfig, SeedLinkStationKey,
    SeedLinkStationSubscription, SeedLinkTransportSecurity, SequenceDisposition, StationXmlLimits,
    StationXmlSnapshotProvenance, admit_stationxml,
};
use tokio::sync::{Semaphore, mpsc, watch};

use super::{
    Authority, AuthorityClock, Dispatch, Journal, MAX_QUEUE_RESIDENCE_NANOS, QueuedInput, Route,
    Station, Work,
};
use crate::development_regional::JournalWork;

#[path = "../../../tests/common/regional.rs"]
mod regional_fixture;

type TestResult = Result<(), Box<dyn Error>>;

struct Fixture {
    dispatch: Dispatch,
    station: Station,
    key: SeedLinkStationKey,
    other: SeedLinkStationKey,
    clock: ManualClock,
    queue: mpsc::Receiver<QueuedInput>,
    events: synchronous::Receiver<JournalWork>,
}

impl Fixture {
    fn new(capacity: usize) -> Result<Self, Box<dyn Error>> {
        let key = SeedLinkStationKey::new("XF", regional_fixture::STATIONS[0])?;
        let other = SeedLinkStationKey::new("XF", regional_fixture::STATIONS[1])?;
        let clock = ManualClock::new(
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_800_000_000_000_000_000)?),
            MonotonicTimestamp::from_nanos(0),
        );
        let authority = || {
            Arc::new(Authority {
                failure: Mutex::new(None),
                stop: watch::channel(false).0,
                leases: Mutex::new(Vec::new()),
            })
        };
        let shared_clock = Arc::new(AuthorityClock {
            inner: Arc::new(clock.clone()),
            last: Mutex::new(None),
            authority: authority(),
        });
        let (logger, events) = synchronous::sync_channel(32);
        let journal = Journal {
            sender: logger,
            sealed: Arc::default(),
            authority: authority(),
            terminal: None,
        };
        let (sender, queue) = mpsc::channel(capacity);
        let state = Arc::default();
        let session = SeedLinkSessionConfig::new(
            SeedLinkEndpoint::new(
                "127.0.0.1".to_owned(),
                18000,
                SeedLinkTransportSecurity::Plaintext,
            )?,
            SeedLinkProtocol::V4,
            vec![SeedLinkStationSubscription::new(
                key.clone(),
                vec!["00_H_H_Z.3D".to_owned()],
            )?],
            Some("authored-shadow-daemon/1".to_owned()),
            Duration::from_secs(1),
            Duration::from_secs(1),
            FrameLimits::new(1024, 1296, Duration::from_secs(1))?,
        )?;
        let metadata = admit_stationxml(
            regional_fixture::metadata("2000", "Authored shadow daemon regression").as_bytes(),
            StationXmlSnapshotProvenance::new(
                ProviderId::new("test-metadata")?,
                EndpointId::new("test-metadata-endpoint")?,
                TransportSessionId::new("test-metadata-session")?,
                clock.now()?.utc,
                "https://metadata.invalid/authored.xml",
            )?,
            StationXmlLimits::default(),
        )?;
        let station = Station {
            name: super::wire_station(&key),
            ingress: SeedLinkIngressConnection::new(
                ProviderId::new("test-a")?,
                EndpointId::new("seedlink4+plaintext://127.0.0.1:18000")?,
                session,
            )?,
            pipeline: super::ShadowDetectorInputPipeline::new(
                eew_backend::live_station::development_input_config()?,
            ),
            metadata: Arc::new([metadata]),
            clock: shared_clock.clone(),
            journal: journal.clone(),
            state: Arc::clone(&state),
            generation: 0,
            counters: super::StationCounters::default(),
            failure: None,
        };
        let (other_sender, _other_queue) = mpsc::channel(capacity);
        let dispatch = Dispatch {
            stations: [
                (
                    key.clone(),
                    Route {
                        selected: "a".to_owned(),
                        sender,
                        state,
                    },
                ),
                (
                    other.clone(),
                    Route {
                        selected: "b".to_owned(),
                        sender: other_sender,
                        state: Arc::default(),
                    },
                ),
            ]
            .into(),
            clock: shared_clock,
            journal,
            bytes: Arc::new(Semaphore::new(16_384)),
            persistence: super::PersistenceCounters::default(),
        };
        Ok(Self {
            dispatch,
            station,
            key,
            other,
            clock,
            queue,
            events,
        })
    }

    fn input(&self, sequence: u64) -> Result<PreparedRawInput, Box<dyn Error>> {
        let epoch = self.clock.now()?;
        let source = "SEEDLINK:XF_REG01:00_H_H_Z.3D";
        let stamp = RawRecordMetadata::new(
            RecordIdentity::new(
                ProviderId::new("test-a")?,
                EndpointId::new("seedlink4+plaintext://127.0.0.1:18000")?,
                TransportSessionId::new("authored-session")?,
                SourceIdentity::new(source, source)?,
                RecordSequence::new(sequence)?,
            ),
            epoch.utc,
            epoch.monotonic,
            EvidenceClass::SyntheticFaultInjection,
        );
        let packet = regional_fixture::frame(
            regional_fixture::STATIONS[0],
            regional_fixture::CHANNELS[0],
            u8::try_from(sequence)?,
            sequence,
            0,
        )?;
        Ok(PreparedRawInput::new(Arc::new(RawTransportRecord::new(
            stamp, packet,
        )?))?)
    }

    fn observe(&self, input: &PreparedRawInput, outcome: &InputPersistence) {
        let sequence = SequenceDisposition::First {
            current: input.record().metadata().identity().sequence().get(),
        };
        self.dispatch
            .observe("a", Some(&self.key), Some(&sequence), input, outcome);
    }

    fn deliver(&mut self) -> TestResult {
        self.station.process(Work::Input(self.queue.try_recv()?));
        Ok(())
    }

    fn events(&self) -> Vec<serde_json::Value> {
        self.events
            .try_iter()
            .filter_map(|message| match message {
                JournalWork::Event { value, .. } => Some(value),
                JournalWork::Confirm(_) => None,
            })
            .collect()
    }
}

#[test]
fn dsp_processes_before_any_acknowledgement_and_keeps_the_planned_binding() -> TestResult {
    let mut fixture = Fixture::new(1)?;
    let input = fixture.input(1)?;
    fixture.observe(&input, &InputPersistence::Pending);
    fixture.deliver()?;
    fixture
        .clock
        .advance(DurationNanos::from_nanos(MAX_QUEUE_RESIDENCE_NANOS + 1))?;
    fixture.station.process(Work::Advance);
    let events = fixture.events();
    assert_eq!(events[0]["outcome"]["state"], "pending");
    assert_eq!(events[1]["record_type"], "shadow_input");
    assert_eq!(events[1]["planned_record_id"], input.plan().record_id());
    let dsp = events
        .iter()
        .find(|value| value["record_type"] == "shadow_dsp_frame")
        .ok_or("expected actual DSP output ahead of the acknowledgement")?;
    assert_eq!(
        dsp["frame"]["schema_version"],
        "eew.shadow-detector-input-frame.summary/1"
    );
    assert_eq!(dsp["warning_capability"], false);
    assert_eq!(
        fixture.dispatch.persistence.summary()["offered_without_terminal_observation"],
        1
    );

    let directory = tempfile::TempDir::new()?;
    let writer = CaptureWriter::new(Arc::new(FilesystemCaptureStorage::new(directory.path())?));
    let receipt = writer.capture(input.record())?;
    fixture.observe(&input, &InputPersistence::Committed(Box::new(receipt)));
    let terminal = fixture.events();
    assert_eq!(terminal.len(), 1);
    assert_eq!(terminal[0]["outcome"]["state"], "committed");
    assert_eq!(terminal[0]["planned_record_id"], input.plan().record_id());
    assert_eq!(
        fixture.dispatch.persistence.summary()["offered_without_terminal_observation"],
        0
    );
    assert_eq!(fixture.station.ingress.resume().cursor(&fixture.key), None);
    Ok(())
}

#[test]
fn a_known_unwritten_offer_closes_its_persistence_account_without_a_receipt() -> TestResult {
    let fixture = Fixture::new(1)?;
    let staged = fixture.input(1)?;
    fixture.observe(&staged, &InputPersistence::Pending);
    fixture.observe(
        &staged,
        &InputPersistence::Failed(PipelineError::StagedInputNotWritten {
            reason: "authored storage refusal".to_owned(),
        }),
    );
    let other = fixture.input(2)?;
    fixture.observe(
        &other,
        &InputPersistence::Failed(PipelineError::Backpressure { capacity: 1 }),
    );
    assert_eq!(
        fixture.dispatch.persistence.summary(),
        serde_json::json!({
            "offered": 1, "committed": 0, "failed_before_offer": 1, "offered_not_written": 1,
            "outcome_unknown": 0, "offered_without_terminal_observation": 0,
        })
    );
    let events = fixture.events();
    assert_eq!(events.len(), 3);
    assert_eq!(events[0]["outcome"]["state"], "pending");
    assert_eq!(
        events[0]["planned_record_id"],
        events[1]["planned_record_id"]
    );
    assert_eq!(
        events[0]["planned_manifest_sha256"],
        events[1]["planned_manifest_sha256"]
    );
    assert_eq!(events[1]["outcome"]["state"], "failed");
    assert_eq!(events[1]["outcome"]["was_offered"], true);
    assert!(events[1]["outcome"].get("receipt").is_none());
    assert_eq!(events[2]["outcome"]["was_offered"], false);
    Ok(())
}

#[test]
fn pressure_age_and_unknown_capture_invalidate_only_the_selected_station() -> TestResult {
    let mut fixture = Fixture::new(1)?;
    let first = fixture.input(1)?;
    let saturated = fixture.input(2)?;
    fixture.observe(&first, &InputPersistence::Pending);
    fixture.observe(&saturated, &InputPersistence::Pending);
    fixture.deliver()?;
    assert_eq!(fixture.station.counters.stale_generation_withheld, 1);
    assert_eq!(fixture.station.counters.resets, 1);
    fixture.observe(
        &saturated,
        &InputPersistence::OutcomeUnknown(PipelineError::ResponseClosed),
    );
    let expired = fixture.input(3)?;
    fixture.observe(&expired, &InputPersistence::Pending);
    fixture
        .clock
        .advance(DurationNanos::from_nanos(MAX_QUEUE_RESIDENCE_NANOS + 1))?;
    fixture.deliver()?;
    let recovery = fixture.input(4)?;
    fixture.observe(&recovery, &InputPersistence::Pending);
    fixture.deliver()?;
    assert_eq!(fixture.station.counters.expired_queue_inputs, 1);
    assert_eq!(fixture.station.counters.resets, 3);
    assert_eq!(fixture.station.counters.consumed, 1);
    let before_offer = fixture.input(5)?;
    fixture.observe(
        &before_offer,
        &InputPersistence::Failed(PipelineError::Backpressure { capacity: 1 }),
    );
    assert_eq!(
        fixture.dispatch.persistence.summary()["failed_before_offer"],
        1
    );
    assert_eq!(fixture.dispatch.persistence.summary()["outcome_unknown"], 1);
    let unaffected = &fixture.dispatch.stations[&fixture.other].state;
    assert_eq!(unaffected.generation.load(super::Ordering::Acquire), 0);
    assert!(fixture.dispatch.clock.authority.failure().is_none());
    let events = fixture.events();
    assert!(
        events
            .iter()
            .any(|event| event["reason"] == "station_queue_full")
    );
    assert!(
        events
            .iter()
            .any(|event| event["reason"] == "shadow queue residence deadline")
    );
    Ok(())
}

#[test]
fn clock_authority_fault_withholds_already_queued_shadow_work() -> TestResult {
    let mut fixture = Fixture::new(1)?;
    let input = fixture.input(1)?;
    fixture.observe(&input, &InputPersistence::Pending);
    *fixture
        .dispatch
        .clock
        .last
        .lock()
        .map_err(|_| "fixture clock poisoned")? = Some(MonotonicTimestamp::from_nanos(1));
    fixture.deliver()?;
    assert!(fixture.dispatch.clock.authority.failure().is_some());
    assert_eq!(fixture.station.counters.consumed, 0);
    assert_eq!(fixture.events().len(), 1);
    assert!(fixture.dispatch.journal.authority.failure().is_none());
    Ok(())
}

#[test]
fn shadow_journal_pressure_does_not_stop_the_capture_authority() -> TestResult {
    let mut fixture = Fixture::new(1)?;
    let input = fixture.input(1)?;
    for _ in 0..32 {
        fixture.dispatch.journal.emit(serde_json::Value::Null);
    }
    fixture.observe(&input, &InputPersistence::Pending);
    assert!(fixture.queue.try_recv().is_err());
    assert!(fixture.dispatch.journal.authority.failure().is_some());
    assert!(fixture.dispatch.clock.authority.failure().is_none());
    assert_eq!(fixture.dispatch.persistence.summary()["offered"], 1);
    Ok(())
}
