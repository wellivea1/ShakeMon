//! Isolated finite DSP diagnostics from once-stamped, not yet acknowledged input.

use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result};
use eew_capture::CaptureErrorCategory;
use eew_core::{
    Clock, DetectorInputPipelineError, InputPersistence, PipelineError, PreparedRawInput,
    SeedLinkCaptureEvent, SeedLinkIngressConnection, SeedLinkIngressError,
    ShadowDetectorInputFrame, ShadowDetectorInputPipeline,
};
use eew_ingest::{AdmittedStationXmlSnapshot, SeedLinkStationKey, SequenceDisposition};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot, watch},
    task::JoinHandle,
};

use super::{
    Authority, AuthorityClock, DEVELOPMENT_CAPTURE_DRAIN_TIMEOUT, Journal, JournalStoragePolicy,
    PreparedConnection, RegionalConfig, SCIENTIFIC_WORKERS, finish_journal, hash, journal_segments,
    start_selected_journal, station_ingress, wire_station,
};

#[cfg(test)]
mod tests;

// This is a queue residence bound, on the same local monotonic domain as
// acquisition and DSP. It is independent of sample UTC and capture latency.
const MAX_QUEUE_RESIDENCE_NANOS: u64 = eew_core::DEFAULT_COMPONENT_REORDER_WINDOW_NANOS;
const JOURNAL_FILE: &str = "shadow-dsp.jsonl";
const JOURNAL_DIRECTORY: &str = "shadow-dsp.journal";
const JOURNAL_SCHEMA: &str = "eew.development-regional.shadow-dsp/2";

pub(super) fn selection<'a>(
    segment_bytes: Option<usize>,
    limits: impl Iterator<Item = (&'a str, usize)>,
) -> Value {
    let mut selection = json!({
        "policy": "provisional_selected_station_dsp_v2",
        "journal": JOURNAL_FILE,
        "journal_schema": JOURNAL_SCHEMA,
        "journal_location": "primary_run_directory",
        "pending_intake_limits_by_connection": limits.collect::<BTreeMap<_, _>>(),
    });
    if let Some(segment_bytes) = segment_bytes {
        selection["journal"] = json!(JOURNAL_DIRECTORY);
        selection["segmented_journal"] =
            journal_segments::selection(JOURNAL_DIRECTORY, segment_bytes);
    }
    selection
}

fn identify_journal(result: &mut Value, segmented: bool) {
    if segmented {
        result["directory"] = json!(JOURNAL_DIRECTORY);
    } else {
        result["file"] = json!(JOURNAL_FILE);
    }
}

pub(super) fn failure_result(error: &tokio::task::JoinError, segmented: bool) -> Value {
    let mut result = json!({"shadow_failure":error.to_string()});
    identify_journal(&mut result, segmented);
    result
}

pub(super) struct Run {
    pub(super) dispatch: Arc<Dispatch>,
    workers: Vec<(String, JoinHandle<Value>)>,
    journal: Journal,
    writer: oneshot::Receiver<super::JournalSummary>,
    segmented: bool,
}

pub(super) struct Dispatch {
    stations: BTreeMap<SeedLinkStationKey, Route>,
    clock: Arc<AuthorityClock>,
    journal: Journal,
    bytes: Arc<Semaphore>,
    persistence: PersistenceCounters,
}

struct Route {
    selected: String,
    sender: mpsc::Sender<QueuedInput>,
    state: Arc<RouteState>,
}

#[derive(Default)]
struct RouteState {
    generation: AtomicU64,
    dropped: AtomicU64,
}

struct QueuedInput {
    input: PreparedRawInput,
    enqueued_at_nanos: u64,
    generation: u64,
    _bytes: OwnedSemaphorePermit,
}

#[derive(Default)]
struct PersistenceCounters {
    pending: AtomicU64,
    committed: AtomicU64,
    failed_before_offer: AtomicU64,
    offered_not_written: AtomicU64,
    outcome_unknown: AtomicU64,
}

impl PersistenceCounters {
    fn summary(&self) -> Value {
        let pending = self.pending.load(Ordering::Acquire);
        let committed = self.committed.load(Ordering::Acquire);
        let offered_not_written = self.offered_not_written.load(Ordering::Acquire);
        let outcome_unknown = self.outcome_unknown.load(Ordering::Acquire);
        json!({
            "offered": pending, "committed": committed,
            "failed_before_offer": self.failed_before_offer.load(Ordering::Acquire),
            "offered_not_written": offered_not_written,
            "outcome_unknown": outcome_unknown,
            "offered_without_terminal_observation":
                pending.saturating_sub(committed + offered_not_written + outcome_unknown),
        })
    }
}

impl Run {
    pub(super) fn start(
        config: &RegionalConfig,
        groups: &[PreparedConnection],
        storage: JournalStoragePolicy,
        metadata: Arc<[AdmittedStationXmlSnapshot]>,
        clock: Arc<AuthorityClock>,
        descriptor: &[u8],
        selection: &Value,
    ) -> Result<Self> {
        let dsp_config = eew_backend::live_station::development_input_config()?;
        let configuration_sha256 = hash(&serde_json::to_vec(&dsp_config)?);
        let (stop, _) = watch::channel(false);
        let shadow_authority = Arc::new(Authority {
            failure: Mutex::new(None),
            stop,
            leases: Mutex::new(Vec::new()),
        });
        let root = groups[0].configs[0]
            .development_capture()
            .context("primary regional development profile")?
            .run_directory();
        let (journal, writer) =
            start_selected_journal(&root.join(JOURNAL_FILE), storage, shadow_authority, None)?;
        journal.emit(json!({
            "record_type": "header", "schema_version": JOURNAL_SCHEMA,
            "selection": selection,
            "descriptor_sha256": hash(descriptor), "dsp_configuration_sha256": configuration_sha256,
            "station_queue_capacity": config.station_queue_capacity,
            "queued_payload_byte_limit": eew_core::MAX_QUEUED_PAYLOAD_BYTES,
            "queue_residence_limit_nanos": MAX_QUEUE_RESIDENCE_NANOS,
            "scientific_workers": SCIENTIFIC_WORKERS, "warning_capability": false,
        }));
        let slots = Arc::new(Semaphore::new(SCIENTIFIC_WORKERS));
        let mut stations = BTreeMap::new();
        let mut workers = Vec::new();
        for station in &config.stations {
            let key = SeedLinkStationKey::new(&station.network, &station.station)?;
            let selected = &station.selected_connection;
            let group = groups
                .iter()
                .find(|group| &group.id == selected)
                .context("missing selected shadow connection")?;
            let ingress = station_ingress(group, &key)?
                .context("missing selected shadow subscription")?
                .connection;
            let (sender, receiver) = mpsc::channel(config.station_queue_capacity);
            let state = Arc::new(RouteState::default());
            let name = wire_station(&key);
            let worker = Station {
                name: name.clone(),
                ingress,
                pipeline: ShadowDetectorInputPipeline::new(dsp_config),
                metadata: metadata.clone(),
                clock: clock.clone(),
                journal: journal.clone(),
                state: state.clone(),
                generation: 0,
                counters: StationCounters::default(),
                failure: None,
            };
            stations.insert(
                key,
                Route {
                    selected: selected.clone(),
                    sender,
                    state,
                },
            );
            workers.push((name, tokio::spawn(worker.run(receiver, slots.clone()))));
        }
        let dispatch = Arc::new(Dispatch {
            stations,
            clock,
            journal: journal.clone(),
            bytes: Arc::new(Semaphore::new(eew_core::MAX_QUEUED_PAYLOAD_BYTES)),
            persistence: PersistenceCounters::default(),
        });
        Ok(Self {
            dispatch,
            workers,
            journal,
            writer,
            segmented: storage.segment_bytes.is_some(),
        })
    }

    pub(super) async fn finish(self) -> Value {
        let Self {
            dispatch,
            workers,
            journal,
            writer,
            segmented,
        } = self;
        let persistence = dispatch.persistence.summary();
        let shared_authority = dispatch.clock.authority.clone();
        drop(dispatch); // No connector retains a sender once it has finished.
        let deadline = tokio::time::Instant::now() + DEVELOPMENT_CAPTURE_DRAIN_TIMEOUT;
        let mut stations = Vec::new();
        for (name, mut worker) in workers {
            match tokio::time::timeout_at(deadline, &mut worker).await {
                Ok(Ok(summary)) => stations.push(summary),
                _ => {
                    worker.abort();
                    journal
                        .authority
                        .fail("shadow station drain outcome unknown");
                    stations.push(json!({"wire_station": name, "outcome": "unknown"}));
                }
            }
        }
        journal.seal(json!({
            "record_type": "finalization", "authority_failure": shared_authority.failure(),
            "shadow_failure": journal.authority.failure(), "persistence": persistence,
            "stations": stations, "warning_capability": false,
        }));
        let shadow_authority = journal.authority.clone();
        drop(journal);
        let written =
            finish_journal(writer, &shadow_authority, DEVELOPMENT_CAPTURE_DRAIN_TIMEOUT).await;
        let mut result = json!({
            "journal": written, "persistence": persistence,
            "shadow_failure": shadow_authority.failure(), "authority_failure": shared_authority.failure(),
        });
        identify_journal(&mut result, segmented);
        result
    }
}

impl Dispatch {
    pub(super) fn transport_event(&self, connection: &str, event: &SeedLinkCaptureEvent) {
        if super::disrupts_continuity(event) {
            self.invalidate_connection(connection);
        }
    }

    pub(super) fn invalidate_connection(&self, connection: &str) {
        for route in self
            .stations
            .values()
            .filter(|route| route.selected == connection)
        {
            route.state.generation.fetch_add(1, Ordering::AcqRel);
        }
    }

    pub(super) fn observe(
        &self,
        connection: &str,
        station: Option<&SeedLinkStationKey>,
        sequence: Option<&SequenceDisposition>,
        input: &PreparedRawInput,
        persistence: &InputPersistence,
    ) {
        let plan = input.plan();
        let route = station
            .and_then(|key| self.stations.get(key))
            .filter(|route| route.selected == connection);
        let outcome = match persistence {
            InputPersistence::Pending => {
                self.persistence.pending.fetch_add(1, Ordering::AcqRel);
                json!({"state": "pending"})
            }
            InputPersistence::Committed(receipt) if plan.matches_receipt(receipt) => {
                self.persistence.committed.fetch_add(1, Ordering::AcqRel);
                json!({"state": "committed", "receipt": receipt})
            }
            InputPersistence::Committed(_) => {
                self.persistence
                    .outcome_unknown
                    .fetch_add(1, Ordering::AcqRel);
                let reason = "shadow capture acknowledgement differs from prepared input";
                self.clock.authority.fail(reason);
                json!({"state": "outcome_unknown", "category": "integrity", "reason": reason})
            }
            InputPersistence::Failed(error) | InputPersistence::OutcomeUnknown(error) => {
                if let Some(route) = route {
                    route.state.generation.fetch_add(1, Ordering::AcqRel);
                }
                if let PipelineError::Capture(error) = error
                    && error.category() == CaptureErrorCategory::Integrity
                {
                    self.clock
                        .authority
                        .fail(format!("shadow capture integrity: {error}"));
                }
                let (state, counter, was_offered) = match persistence {
                    InputPersistence::Failed(PipelineError::StagedInputNotWritten { .. }) => {
                        ("failed", &self.persistence.offered_not_written, Some(true))
                    }
                    InputPersistence::Failed(_) => {
                        ("failed", &self.persistence.failed_before_offer, Some(false))
                    }
                    _ => ("outcome_unknown", &self.persistence.outcome_unknown, None),
                };
                counter.fetch_add(1, Ordering::AcqRel);
                let mut outcome = json!({
                    "state": state, "category": error.category().as_str(), "reason": error.to_string(),
                });
                if let Some(was_offered) = was_offered {
                    outcome["was_offered"] = json!(was_offered);
                }
                outcome
            }
        };
        if self.journal.authority.failure().is_some() {
            return;
        }
        let Ok(observed_at) = self.clock.now() else {
            return;
        };
        let stamp = input.record().metadata();
        let identity = stamp.identity();
        self.journal.emit(json!({
            "record_type": "capture_persistence", "connection": connection,
            "wire_station": station.map(wire_station), "selected_delivery": route.is_some(),
            "planned_record_id": plan.record_id(), "raw_payload_sha256": plan.payload_sha256(),
            "planned_manifest_sha256": plan.manifest_sha256(), "observed_at": observed_at,
            "provider_id": identity.provider().as_str(), "endpoint_id": identity.endpoint().as_str(),
            "transport_session_id": identity.session().as_str(), "transport_sequence": identity.sequence().get(),
            "transport_source_original": identity.source().original(),
            "transport_source_canonical": identity.source().canonical(),
            "transport_arrival_utc": stamp.arrival_utc(),
            "transport_arrival_monotonic": stamp.arrival_monotonic(),
            "outcome": outcome,
        }));
        let Some(route) = route else { return };
        if !matches!(persistence, InputPersistence::Pending)
            || self.clock.authority.failure().is_some()
            || self.journal.authority.failure().is_some()
        {
            return;
        }
        let (refusal, loss) = if matches!(
            sequence,
            None | Some(
                SequenceDisposition::Duplicate { .. } | SequenceDisposition::Reordered { .. }
            )
        ) {
            ("unproved_transport_order", false)
        } else if let Some(bytes) = u32::try_from(input.record().payload().len())
            .ok()
            .and_then(|length| self.bytes.clone().try_acquire_many_owned(length).ok())
        {
            let queued = QueuedInput {
                input: input.clone(),
                enqueued_at_nanos: observed_at.monotonic.nanos(),
                generation: route.state.generation.load(Ordering::Acquire),
                _bytes: bytes,
            };
            match route.sender.try_send(queued) {
                Ok(()) => return,
                Err(mpsc::error::TrySendError::Full(_)) => ("station_queue_full", true),
                Err(mpsc::error::TrySendError::Closed(_)) => ("station_worker_unavailable", true),
            }
        } else {
            ("shared_payload_budget_exhausted", true)
        };
        if loss {
            route.state.dropped.fetch_add(1, Ordering::AcqRel);
            route.state.generation.fetch_add(1, Ordering::AcqRel);
        }
        self.journal.emit(json!({
            "record_type": "shadow_dispatch_withheld", "wire_station": station.map(wire_station),
            "planned_record_id": plan.record_id(), "planned_manifest_sha256": plan.manifest_sha256(),
            "reason": refusal, "continuity_loss": loss,
        }));
    }
}

#[derive(Default, Serialize)]
struct StationCounters {
    consumed: u64,
    refused: u64,
    frames: u64,
    resets: u64,
    discarded_pending: usize,
    stale_generation_withheld: u64,
    expired_queue_inputs: u64,
    maximum_queue_residence_nanos: u64,
}

struct Station {
    name: String,
    ingress: SeedLinkIngressConnection,
    pipeline: ShadowDetectorInputPipeline,
    metadata: Arc<[AdmittedStationXmlSnapshot]>,
    clock: Arc<AuthorityClock>,
    journal: Journal,
    state: Arc<RouteState>,
    generation: u64,
    counters: StationCounters,
    failure: Option<String>,
}

enum Work {
    Input(QueuedInput),
    Advance,
    Finish,
}

impl Station {
    async fn run(mut self, mut queue: mpsc::Receiver<QueuedInput>, slots: Arc<Semaphore>) -> Value {
        let mut tick = tokio::time::interval(Duration::from_millis(100));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            let work = tokio::select! {
                input = queue.recv() => input.map_or(Work::Finish, Work::Input),
                _ = tick.tick() => Work::Advance,
            };
            let finish = matches!(work, Work::Finish);
            let Ok(permit) = slots.clone().acquire_owned().await else {
                return json!({"wire_station": self.name, "failure": "shadow science slots closed"});
            };
            self = match tokio::task::spawn_blocking(move || {
                let _permit = permit;
                self.process(work);
                self
            })
            .await
            {
                Ok(station) => station,
                Err(error) => return json!({"failure": error.to_string()}),
            };
            if finish {
                return json!({
                    "wire_station": self.name, "failure": self.failure, "generation": self.generation,
                    "queue_drops": self.state.dropped.load(Ordering::Acquire), "counters": self.counters,
                });
            }
        }
    }

    fn sync_generation(&mut self) -> bool {
        let generation = self.state.generation.load(Ordering::Acquire);
        if self.generation == generation {
            return true;
        }
        match self.pipeline.reset_preserving_closed_progress() {
            Ok(discarded) => {
                self.generation = generation;
                self.counters.resets += 1;
                self.counters.discarded_pending += discarded;
                self.journal.emit(json!({
                    "record_type": "shadow_reset", "wire_station": self.name, "generation": generation,
                    "pending_records_discarded": discarded, "closed_progress_preserved": true,
                }));
                true
            }
            Err(error) => {
                self.failure = Some(error.to_string());
                false
            }
        }
    }

    fn process(&mut self, work: Work) {
        if self.failure.is_some()
            || self.clock.authority.failure().is_some()
            || self.journal.authority.failure().is_some()
            || !self.sync_generation()
        {
            return;
        }
        match work {
            Work::Input(queued) => self.consume(queued),
            Work::Advance => match self.pipeline.advance(self.clock.as_ref()) {
                Ok(frames) => self.emit_frames(frames),
                Err(error) => self.refuse(None, error.to_string(), is_clock_error(&error)),
            },
            Work::Finish => match self.pipeline.finish(self.clock.as_ref()) {
                Ok(frames) => self.emit_frames(frames),
                Err(error) => self.refuse(None, error.to_string(), is_clock_error(&error)),
            },
        }
    }

    fn consume(&mut self, queued: QueuedInput) {
        if queued.generation != self.generation {
            self.counters.stale_generation_withheld += 1;
            return;
        }
        let Ok(started) = self.clock.now() else {
            return;
        };
        let Some(age) = started
            .monotonic
            .nanos()
            .checked_sub(queued.enqueued_at_nanos)
        else {
            self.clock
                .authority
                .fail("shadow queue monotonic clock moved backwards");
            return;
        };
        self.counters.maximum_queue_residence_nanos =
            self.counters.maximum_queue_residence_nanos.max(age);
        let plan = queued.input.plan();
        if age > MAX_QUEUE_RESIDENCE_NANOS {
            self.counters.expired_queue_inputs += 1;
            self.refuse(
                Some(&queued.input),
                "shadow queue residence deadline".to_owned(),
                false,
            );
            return;
        }
        let metadata: Vec<_> = self.metadata.iter().collect();
        match self.ingress.ingest_shadow(
            &mut self.pipeline,
            &queued.input,
            &metadata,
            self.clock.as_ref(),
        ) {
            Ok((observation, frames)) => {
                let Ok(completed) = self.clock.now() else {
                    return;
                };
                if !self.current() {
                    self.counters.stale_generation_withheld += 1;
                    return;
                }
                self.counters.consumed += 1;
                self.journal.emit(json!({
                    "record_type": "shadow_input", "wire_station": self.name, "generation": self.generation,
                    "planned_record_id": plan.record_id(), "planned_manifest_sha256": plan.manifest_sha256(),
                    "raw_payload_sha256": plan.payload_sha256(), "observation": observation, "queue_residence_nanos": age,
                    "processing_started_at": started, "processing_completed_at": completed,
                }));
                self.emit_frames(frames);
            }
            Err(error) => {
                let clock_error =
                    matches!(&error, SeedLinkIngressError::Dsp(error) if is_clock_error(error));
                self.refuse(Some(&queued.input), error.to_string(), clock_error);
            }
        }
    }

    fn current(&self) -> bool {
        self.state.generation.load(Ordering::Acquire) == self.generation
            && self.clock.authority.failure().is_none()
            && self.journal.authority.failure().is_none()
    }

    fn emit_frames(&mut self, frames: Vec<ShadowDetectorInputFrame>) {
        for frame in frames {
            if !self.current() {
                break;
            }
            self.counters.frames += 1;
            self.journal.emit(json!({
                "record_type": "shadow_dsp_frame", "wire_station": self.name,
                "generation": self.generation, "frame": frame.summary(), "warning_capability": false,
            }));
        }
    }

    fn refuse(&mut self, input: Option<&PreparedRawInput>, reason: String, clock_error: bool) {
        if clock_error {
            self.clock
                .authority
                .fail(format!("shadow DSP clock: {reason}"));
        } else {
            self.state.generation.fetch_add(1, Ordering::AcqRel);
        }
        self.counters.refused += 1;
        self.journal.emit(json!({
            "record_type": "shadow_processing_refused", "wire_station": self.name,
            "generation": self.generation, "reason": reason,
            "planned_record_id": input.map(|input| input.plan().record_id()),
            "planned_manifest_sha256": input.map(|input| input.plan().manifest_sha256()),
        }));
    }
}

fn is_clock_error(error: &DetectorInputPipelineError) -> bool {
    matches!(
        error,
        DetectorInputPipelineError::Clock(_)
            | DetectorInputPipelineError::ProcessingClockMovedBackwards { .. }
            | DetectorInputPipelineError::ProcessingBeforeFirstObservation { .. }
    )
}
