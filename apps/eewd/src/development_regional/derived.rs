//! Bounded independent scientific consumers of the ordered station journal.

use std::{
    collections::BTreeMap,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use eew_core::{Clock, ClockReading, DEVELOPMENT_CAPTURE_DRAIN_TIMEOUT};
use eew_domain::MonotonicTimestamp;
use eew_ingest::SeedLinkStationKey;
use eew_protocol::{OpaqueId, ProductEnvelope, Sha256Hex};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, oneshot, watch};

use super::{
    Authority, AuthorityClock, Journal, JournalStoragePolicy, JournalSummary, finish_journal,
    journal_segments, start_selected_journal,
};

const TASKS: usize = 16;
pub(super) const MAX_PROJECTION_BATCHES: usize = 64;
const INPUT_BYTES: usize = 16 * 1024 * 1024;
const PRODUCTS_BYTES: usize = 4 * 1024 * 1024;
pub(super) const SEGMENT_BYTES: usize = 8 * 1024 * 1024;
const MAX_AGE_NANOS: u64 = 2_000_000_000;
const POLL: Duration = Duration::from_millis(20);
pub(super) fn declaration(directory: &str) -> Value {
    json!({
        "pending_batches":TASKS,"in_flight_batches":1,
        "pending_and_in_flight_payload_bytes":INPUT_BYTES,"maximum_queue_age_nanos":MAX_AGE_NANOS,
        "journal":journal_segments::selection(directory, SEGMENT_BYTES),
        "warning_capability":false,
    })
}

pub(super) trait Input: Send + 'static {
    fn accounted_bytes(&self) -> Result<usize>;
    fn withdrawal_trigger(&self) -> Option<(&'static str, &SeedLinkStationKey)> {
        None
    }
}

#[derive(Serialize)]
pub(super) struct ProjectionBatchIdentity {
    pub(super) offered_at: ClockReading,
    pub(super) sha256: Sha256Hex,
}

pub(super) struct GridInputCut {
    pub(super) checked: ClockReading,
    pub(super) combined_sha256: Option<Sha256Hex>,
    pub(super) batches: Vec<ProjectionBatchIdentity>,
}

pub(super) trait Track: Send + 'static {
    type Input: Input;
    const NAME: &'static str;
    const UPDATE: &'static str;
    const JOURNAL_FILE: &'static str;

    fn update(
        &mut self,
        work: Option<&Self::Input>,
        clock: &dyn Clock,
    ) -> Result<Vec<ProductEnvelope>>;
    fn update_projection_cut(
        &mut self,
        _batches: &mut [Batch<Self::Input>],
        _clock: &dyn Clock,
    ) -> Result<Vec<ProductEnvelope>> {
        anyhow::bail!("bounded projection collection is unavailable for this track")
    }

    fn withdraw(
        &mut self,
        confirmed: &[ProductEnvelope],
        reading: ClockReading,
        reason: &str,
    ) -> Result<Vec<ProductEnvelope>>;
    fn grid_input_cut(&self) -> Option<&GridInputCut> {
        None
    }
    fn admitted(&self, _heads: &BTreeMap<OpaqueId, ProductEnvelope>) {}
    fn summary(&self) -> Value;
}

pub(super) fn product_bytes(products: &[ProductEnvelope]) -> Result<usize> {
    Ok(products.iter().try_fold(0_usize, |total, product| {
        Ok::<_, serde_json::Error>(total.saturating_add(serde_json::to_vec(product)?.len()))
    })?)
}

#[derive(Default)]
pub(super) struct Status {
    failure: Mutex<Option<String>>,
    accepted: AtomicU64,
    refused: AtomicU64,
}

impl Status {
    pub(super) fn fail(&self, reason: impl Into<String>) {
        if let Ok(mut failure) = self.failure.lock() {
            failure.get_or_insert_with(|| reason.into());
        }
    }

    pub(super) fn failure(&self) -> Option<String> {
        self.failure.lock().map_or_else(
            |_| Some("regional direct-motion admission state poisoned".to_owned()),
            |failure| failure.clone(),
        )
    }
}

pub(super) struct Batch<Work> {
    pub(super) work: Work,
    pub(super) offered_at: ClockReading,
    _bytes: OwnedSemaphorePermit,
}

#[derive(Clone)]
pub(super) struct Dispatch<Work> {
    sender: mpsc::SyncSender<Batch<Work>>,
    name: &'static str,
    bytes: Arc<Semaphore>,
    pub(super) status: Arc<Status>,
    clock: Arc<AuthorityClock>,
}

impl<Work: Input> Dispatch<Work> {
    pub(super) fn channel(
        name: &'static str,
        clock: Arc<AuthorityClock>,
    ) -> (Self, mpsc::Receiver<Batch<Work>>) {
        let (sender, receiver) = mpsc::sync_channel(TASKS);
        (
            Self {
                sender,
                name,
                bytes: Arc::new(Semaphore::new(INPUT_BYTES)),
                status: Arc::new(Status::default()),
                clock,
            },
            receiver,
        )
    }
    pub(super) fn counts(&self) -> (u64, u64) {
        (
            self.status.accepted.load(Ordering::Acquire),
            self.status.refused.load(Ordering::Acquire),
        )
    }
    pub(super) fn failed(&self) -> bool {
        self.status.failure().is_some()
    }

    pub(super) fn offer(&self, work: Work) {
        if self.status.failure().is_some() {
            self.status.refused.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let result = (|| -> Result<()> {
            let offered_at = self.clock.now()?;
            let size = work.accounted_bytes()?;
            let bytes = self
                .bytes
                .clone()
                .try_acquire_many_owned(u32::try_from(size)?)
                .with_context(|| format!("regional {} pending bytes exceeded", self.name))?;
            self.sender
                .try_send(Batch {
                    work,
                    offered_at,
                    _bytes: bytes,
                })
                .map_err(|error| match error {
                    mpsc::TrySendError::Full(_) => {
                        anyhow::anyhow!("regional {} pending batches exceeded", self.name)
                    }
                    mpsc::TrySendError::Disconnected(_) => {
                        anyhow::anyhow!("regional {} worker unavailable", self.name)
                    }
                })?;
            Ok(())
        })();
        if let Err(error) = result {
            self.status.refused.fetch_add(1, Ordering::Relaxed);
            self.status.fail(error.to_string());
        } else {
            self.status.accepted.fetch_add(1, Ordering::Relaxed);
        }
    }
}

pub(super) struct Run<Engine: Track> {
    pub(super) dispatch: Dispatch<Engine::Input>,
    completed: oneshot::Receiver<Value>,
    writer: oneshot::Receiver<JournalSummary>,
    authority: Arc<Authority>,
}

impl<Engine: Track> Run<Engine> {
    pub(super) fn start(
        root: &Path,
        minimum_free_bytes: u64,
        engine: Engine,
        started: ClockReading,
        clock: Arc<AuthorityClock>,
        header: Value,
        projection_interval: Option<Duration>,
    ) -> Result<Self> {
        let (stop, _) = watch::channel(false);
        let authority = Arc::new(Authority {
            failure: Mutex::new(None),
            stop,
            leases: Mutex::new(Vec::new()),
        });
        let storage = JournalStoragePolicy {
            encoding: journal_segments::Encoding::Jsonl,
            maximum_epochs: None,
            minimum_free_bytes,
            segment_bytes: Some(SEGMENT_BYTES),
        };
        let (journal, writer) = start_selected_journal(
            &root.join(Engine::JOURNAL_FILE),
            storage,
            authority.clone(),
            None,
        )?;
        let mut header = header;
        header["record_type"] = json!("header");
        header["started_at"] = json!(started);
        header["data_age_qualified"] = json!(false);
        header["warning_capability"] = json!(false);
        ensure!(
            journal.try_emit(header),
            "regional {} header admission failed",
            Engine::NAME,
        );
        let (dispatch, receiver) = Dispatch::channel(Engine::NAME, clock.clone());
        let (complete, completed) = oneshot::channel();
        let worker = Worker {
            clock: clock.clone(),
            status: dispatch.status.clone(),
            journal,
            engine,
            heads: BTreeMap::new(),
            processed: 0,
            admitted_products: 0,
            maximum_age: 0,
            projection_interval,
        };
        thread::Builder::new()
            .name(format!("eew-regional-{}", Engine::NAME))
            .spawn(move || {
                complete.send(worker.run(&receiver)).unwrap_or(());
            })?;
        Ok(Self {
            dispatch,
            completed,
            writer,
            authority,
        })
    }

    pub(super) async fn finish(self) -> Value {
        let Self {
            dispatch,
            completed,
            writer,
            authority,
        } = self;
        let status = dispatch.status.clone();
        drop(dispatch);
        let deadline = DEVELOPMENT_CAPTURE_DRAIN_TIMEOUT;
        let mut result = match tokio::time::timeout(deadline, completed).await {
            Ok(Ok(result)) => result,
            _ => {
                status.fail(format!("regional {} worker outcome unknown", Engine::NAME));
                json!({"failure":status.failure(),"terminal_generated":false,"warning_capability":false})
            }
        };
        let written = finish_journal(writer, &authority, deadline).await;
        let closed = result["terminal_generated"] == true
            && written.as_ref().is_some_and(|journal| {
                journal.failure.is_none()
                    && journal
                        .segments
                        .as_ref()
                        .is_some_and(journal_segments::Summary::terminal_confirmed)
            })
            && authority.failure().is_none();
        result["journal_terminal_state"] = json!(if closed { "closed" } else { "unconfirmed" });
        let accepted = status.accepted.load(Ordering::Acquire);
        result["accepted_batches"] = json!(accepted);
        result["refused_batches"] = json!(status.refused.load(Ordering::Acquire));
        result["unprocessed_accepted_batches"] = json!(
            result["processed_batches"]
                .as_u64()
                .map(|processed| accepted.saturating_sub(processed))
        );
        result["journal"] = json!(written);
        result
    }
}

struct Worker<Engine> {
    clock: Arc<AuthorityClock>,
    status: Arc<Status>,
    journal: Journal,
    engine: Engine,
    heads: BTreeMap<OpaqueId, ProductEnvelope>,
    processed: u64,
    admitted_products: u64,
    maximum_age: u64,
    projection_interval: Option<Duration>,
}

fn collect_projection<Work>(
    first: Batch<Work>,
    receiver: &mpsc::Receiver<Batch<Work>>,
    interval: Duration,
) -> Vec<Batch<Work>> {
    // Stop at the first input's cut even if producers are continuously ready.
    let deadline = Instant::now() + interval;
    let mut batches = vec![first];
    while batches.len() < MAX_PROJECTION_BATCHES {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        match receiver.recv_timeout(left) {
            Ok(batch) => batches.push(batch),
            Err(_) => break,
        }
    }
    batches
}

impl<Engine: Track> Worker<Engine> {
    fn process(&mut self, receiver: &mpsc::Receiver<Batch<Engine::Input>>) -> Result<()> {
        loop {
            if self.status.failure().is_some()
                || self.clock.authority.failure().is_some()
                || self.journal.authority.failure().is_some()
            {
                return Ok(());
            }
            let next = match receiver.recv_timeout(POLL) {
                Ok(batch) => Some(batch),
                Err(mpsc::RecvTimeoutError::Timeout) if !self.heads.is_empty() => None,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
            };
            match (self.projection_interval, next) {
                (Some(interval), Some(first)) => {
                    let mut batches = collect_projection(first, receiver, interval);
                    let reading = self.clock.now()?;
                    for batch in &batches {
                        self.observe_input_age(reading, batch.offered_at)?;
                    }
                    // The queue may have failed while inputs were being collected.
                    if self.status.failure().is_some() || self.clock.authority.failure().is_some() {
                        return Ok(());
                    }
                    let offered_at = batches
                        .first()
                        .context("empty projection collection")?
                        .offered_at;
                    let products = self
                        .engine
                        .update_projection_cut(&mut batches, self.clock.as_ref())?;
                    self.publish(products, Some(offered_at), None)?;
                    self.processed += u64::try_from(batches.len())?;
                }
                (_, next) => {
                    if let Some(batch) = &next {
                        self.observe_input_age(self.clock.now()?, batch.offered_at)?;
                    } else {
                        self.clock.now()?;
                    }
                    let work = next.as_ref().map(|batch| &batch.work);
                    let products = self.engine.update(work, self.clock.as_ref())?;
                    self.publish(
                        products,
                        next.as_ref().map(|batch| batch.offered_at),
                        work.and_then(Input::withdrawal_trigger),
                    )?;
                    self.processed += u64::from(next.is_some());
                }
            }
        }
    }

    fn observe_input_age(&mut self, reading: ClockReading, offered_at: ClockReading) -> Result<()> {
        let age = reading
            .monotonic
            .nanos()
            .checked_sub(offered_at.monotonic.nanos())
            .context("regional derived-product admission clock regressed")?;
        self.maximum_age = self.maximum_age.max(age);
        ensure!(
            age < MAX_AGE_NANOS,
            "regional {} pending input too old",
            Engine::NAME
        );
        Ok(())
    }

    fn publish(
        &mut self,
        products: Vec<ProductEnvelope>,
        offered_at: Option<ClockReading>,
        withdrawal_trigger: Option<(&'static str, &SeedLinkStationKey)>,
    ) -> Result<()> {
        let input = self.engine.grid_input_cut();
        let has_products = !products.is_empty();
        if !has_products && input.is_none_or(|cut| cut.batches.is_empty()) {
            return Ok(());
        }
        ensure!(
            serde_json::to_vec(&products)?.len() <= PRODUCTS_BYTES,
            "regional {} publication bytes exceeded",
            Engine::NAME,
        );
        let mut update = json!({
            "record_type":Engine::UPDATE,"station_admission_clock":offered_at,
            "products":products,"warning_capability":false,
        });
        if let Some((trigger, station)) = withdrawal_trigger {
            update["withdrawal_trigger"] = json!(trigger);
            update["withdrawal_station"] = json!({
                "network": station.network(), "station": station.station(),
            });
        }
        if let Some(input) = input {
            update["grid_input_check_clock"] = json!(input.checked);
            update["station_motion_batch_sha256"] = json!(input.combined_sha256);
            if !input.batches.is_empty() {
                update["station_motion_input_batches"] = json!(input.batches);
            }
        }
        let mut prospective: BTreeMap<_, _> = self.heads.iter().collect();
        for product in &products {
            if product.lifecycle.is_current() {
                prospective.insert(&product.product_id, product);
            } else {
                prospective.remove(&product.product_id);
            }
        }
        let head_bytes = prospective.into_values().try_fold(0_usize, |total, head| {
            Ok::<_, serde_json::Error>(total.saturating_add(serde_json::to_vec(head)?.len()))
        })?;
        ensure!(
            head_bytes <= PRODUCTS_BYTES,
            "regional {} current-head bytes exceeded",
            Engine::NAME
        );
        let admission =
            self.status.failure.lock().map_err(|_| {
                anyhow::anyhow!("regional derived-product admission state poisoned")
            })?;
        if admission.is_some() || self.clock.authority.failure().is_some() {
            return Ok(());
        }
        let reading = self.clock.now()?;
        for product in products
            .iter()
            .filter(|product| product.lifecycle.is_current())
        {
            let expiry: MonotonicTimestamp =
                serde_json::from_value(product.payload["live_timing"]["expiry_monotonic"].clone())?;
            ensure!(
                reading.monotonic < expiry,
                "regional {} publication missed its lease",
                Engine::NAME
            );
        }
        update["processing_clock"] = json!(reading);
        ensure!(
            self.journal.try_emit(update),
            "regional {} journal admission failed",
            Engine::NAME,
        );
        self.admitted_products += u64::try_from(products.len())?;
        for product in products {
            if product.lifecycle.is_current() {
                self.heads.insert(product.product_id.clone(), product);
            } else {
                self.heads.remove(&product.product_id);
            }
        }
        drop(admission);
        if has_products {
            self.engine.admitted(&self.heads);
        }
        Ok(())
    }

    fn run(mut self, receiver: &mpsc::Receiver<Batch<Engine::Input>>) -> Value {
        if let Err(error) = self.process(receiver) {
            self.status.fail(error.to_string());
        }
        let reading = self.clock.now().ok();
        let last_admitted_heads = self.heads.len();
        let failure = self
            .status
            .failure()
            .or_else(|| self.clock.authority.failure())
            .or_else(|| self.journal.authority.failure());
        let terminal = reading.and_then(|reading| {
            let heads = std::mem::take(&mut self.heads)
                .into_values()
                .collect::<Vec<_>>();
            let ended = format!("finite regional {} run ended", Engine::NAME);
            self.engine
                .withdraw(&heads, reading, failure.as_deref().unwrap_or(&ended))
                .inspect_err(|error| self.status.fail(error.to_string()))
                .ok()
        });
        let terminal_generated = terminal.is_some();
        let result = json!({
            "processing":self.engine.summary(), "failure":self.status.failure().or(failure),
            "processed_batches":self.processed, "peak_dequeued_age_nanos":self.maximum_age,
            "journal_admitted_products":self.admitted_products,
            "last_admitted_heads_before_finalization":last_admitted_heads,
            "terminal_generated":terminal_generated, "warning_capability":false,
        });
        self.journal.seal(json!({
            "record_type":"finalization","processing_clock":reading,
            "products":terminal,"projection":result,"warning_capability":false,
        }));
        result
    }
}
