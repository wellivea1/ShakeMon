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

pub(super) const TASKS: usize = 16;
pub(super) const MAX_PROJECTION_BATCHES: usize = 64;
// At the largest projection interval this bounds queued cuts to a nominal
// 1.5 seconds of collection. The observed two-second input-age limit still
// controls admission to the projector.
pub(super) const PENDING_PROJECTIONS: usize = 3;
pub(super) const INPUT_BYTES: usize = 16 * 1024 * 1024;
// Close a cut under burst load before the shared byte budget fills. This is
// a target for collection, since one indivisible input may cross it.
pub(super) const PROJECTION_TARGET_BYTES: usize = INPUT_BYTES / (PENDING_PROJECTIONS + 1);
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

pub(super) fn journal_storage(
    minimum_free_bytes: u64,
    maximum_epochs: Option<u8>,
) -> JournalStoragePolicy {
    JournalStoragePolicy {
        encoding: if maximum_epochs.is_some() {
            journal_segments::Encoding::GzipCompactEpoch
        } else {
            journal_segments::Encoding::Jsonl
        },
        maximum_epochs,
        minimum_free_bytes,
        segment_bytes: Some(SEGMENT_BYTES),
    }
}

pub(super) trait Input: Send + 'static {
    fn accounted_bytes(&self) -> Result<usize>;
    fn withdrawal_trigger(&self) -> Option<(&'static str, &SeedLinkStationKey)> {
        None
    }
}

#[derive(serde::Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ProjectionBatchIdentity {
    pub(super) offered_at: ClockReading,
    pub(super) sha256: Sha256Hex,
}

#[derive(Clone, Copy, PartialEq, Eq, serde::Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum PublicationLeaseStage {
    Computation,
    Admission,
}

#[derive(Clone, Copy, serde::Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PublicationLeaseMiss {
    pub(super) stage: PublicationLeaseStage,
    pub(super) expiry_monotonic: MonotonicTimestamp,
    pub(super) observed_at: ClockReading,
}

pub(super) struct GridInputCut {
    pub(super) checked: ClockReading,
    pub(super) combined_sha256: Option<Sha256Hex>,
    pub(super) batches: Vec<ProjectionBatchIdentity>,
    pub(super) lease_miss: Option<PublicationLeaseMiss>,
}

pub(super) trait Track: Send + 'static {
    type Input: Input;
    const NAME: &'static str;
    const UPDATE: &'static str;
    const JOURNAL_FILE: &'static str;
    const ADMISSION_CLOCK: &'static str = "station_admission_clock";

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
    fn retry_at(&self) -> Option<MonotonicTimestamp> {
        None
    }
    fn recover_publication_lease(
        &mut self,
        _confirmed: &[ProductEnvelope],
        _reading: ClockReading,
    ) -> Result<Vec<ProductEnvelope>> {
        anyhow::bail!("regional {} publication missed its lease", Self::NAME)
    }
    fn take_fit_work_transition(&mut self) -> Option<eew_backend::source::live::FitWorkTransition> {
        None
    }
    fn publication_expiry(
        product: &ProductEnvelope,
        _batch: &[ProductEnvelope],
    ) -> Result<Option<MonotonicTimestamp>> {
        Ok(Some(serde_json::from_value(
            product.payload["live_timing"]["expiry_monotonic"].clone(),
        )?))
    }
    fn admitted(&self, _heads: &BTreeMap<OpaqueId, ProductEnvelope>) {}
    fn admitted_batch(&self, _products: &[ProductEnvelope]) {}
    fn terminal_admitted(&self, _products: &[ProductEnvelope]) {}
    fn stopped(&self) {}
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
    byte_permit: OwnedSemaphorePermit,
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
                    byte_permit: bytes,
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
        storage: JournalStoragePolicy,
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
        let inbox = match projection_interval {
            Some(interval) => Inbox::Projections(start_projection_collector(
                receiver,
                interval,
                dispatch.status.clone(),
            )?),
            None => Inbox::Batches(receiver),
        };
        let (complete, completed) = oneshot::channel();
        let worker = Worker {
            clock: clock.clone(),
            status: dispatch.status.clone(),
            journal,
            engine,
            heads: BTreeMap::new(),
            processed: 0,
            admitted_products: 0,
            recovered_publication_leases: 0,
            maximum_age: 0,
        };
        thread::Builder::new()
            .name(format!("eew-regional-{}", Engine::NAME))
            .spawn(move || {
                complete.send(worker.run(&inbox)).unwrap_or(());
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
    recovered_publication_leases: u64,
    maximum_age: u64,
}

enum Inbox<Work> {
    Batches(mpsc::Receiver<Batch<Work>>),
    Projections(mpsc::Receiver<Vec<Batch<Work>>>),
}

enum PendingWork<Work> {
    Batch(Batch<Work>),
    Projection(Vec<Batch<Work>>),
}

impl<Work> Inbox<Work> {
    fn receive(&self) -> Result<PendingWork<Work>, mpsc::RecvTimeoutError> {
        match self {
            Self::Batches(receiver) => receiver.recv_timeout(POLL).map(PendingWork::Batch),
            Self::Projections(receiver) => receiver.recv_timeout(POLL).map(PendingWork::Projection),
        }
    }
}

fn start_projection_collector<Work: Send + 'static>(
    receiver: mpsc::Receiver<Batch<Work>>,
    interval: Duration,
    status: Arc<Status>,
) -> std::io::Result<mpsc::Receiver<Vec<Batch<Work>>>> {
    let (send_projection, projections) = mpsc::sync_channel(PENDING_PROJECTIONS);
    drop(
        thread::Builder::new()
            .name("eew-regional-direct-motion-collection".to_owned())
            .spawn(move || {
                while status.failure().is_none() {
                    let first = match receiver.recv_timeout(POLL) {
                        Ok(batch) => batch,
                        Err(mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    };
                    let cut = collect_projection(first, &receiver, interval);
                    if let Err(error) = send_projection.try_send(cut) {
                        if matches!(error, mpsc::TrySendError::Full(_)) {
                            status.fail("regional direct-motion pending projections exceeded");
                        }
                        break;
                    }
                }
            })?,
    );
    Ok(projections)
}

fn collect_projection<Work>(
    first: Batch<Work>,
    receiver: &mpsc::Receiver<Batch<Work>>,
    interval: Duration,
) -> Vec<Batch<Work>> {
    // Stop at the first input's cut even if producers are continuously ready.
    let deadline = Instant::now() + interval;
    let mut bytes = first.byte_permit.num_permits();
    let mut batches = vec![first];
    while batches.len() < MAX_PROJECTION_BATCHES && bytes < PROJECTION_TARGET_BYTES {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        match receiver.recv_timeout(left) {
            Ok(batch) => {
                bytes += batch.byte_permit.num_permits();
                batches.push(batch);
            }
            Err(_) => break,
        }
    }
    batches
}

impl<Engine: Track> Worker<Engine> {
    fn process(&mut self, inbox: &Inbox<Engine::Input>) -> Result<()> {
        loop {
            if self.status.failure().is_some()
                || self.clock.authority.failure().is_some()
                || self.journal.authority.failure().is_some()
            {
                return Ok(());
            }
            let next = match inbox.receive() {
                Ok(work) => Some(work),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if self.heads.is_empty() {
                        let Some(retry_at) = self.engine.retry_at() else {
                            continue;
                        };
                        if self.clock.now()?.monotonic < retry_at {
                            continue;
                        }
                    }
                    None
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
            };
            match next {
                Some(PendingWork::Projection(mut batches)) => {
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
                    let processed = u64::try_from(batches.len())?;
                    drop(batches);
                    self.publish(products, Some(offered_at), None)?;
                    self.processed += processed;
                }
                Some(PendingWork::Batch(batch)) => {
                    self.observe_input_age(self.clock.now()?, batch.offered_at)?;
                    let products = self.engine.update(Some(&batch.work), self.clock.as_ref())?;
                    self.publish(
                        products,
                        Some(batch.offered_at),
                        batch.work.withdrawal_trigger(),
                    )?;
                    self.processed += 1;
                }
                None => {
                    self.clock.now()?;
                    let products = self.engine.update(None, self.clock.as_ref())?;
                    self.publish(products, None, None)?;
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
        mut products: Vec<ProductEnvelope>,
        offered_at: Option<ClockReading>,
        withdrawal_trigger: Option<(&'static str, &SeedLinkStationKey)>,
    ) -> Result<()> {
        let source_fit_work = self.engine.take_fit_work_transition();
        let input = self.engine.grid_input_cut();
        let mut lease_miss = input.and_then(|cut| cut.lease_miss);
        if products.is_empty()
            && lease_miss.is_none()
            && input.is_none_or(|cut| cut.batches.is_empty())
            && source_fit_work.is_none()
        {
            return Ok(());
        }
        ensure!(
            serde_json::to_vec(&products)?.len() <= PRODUCTS_BYTES,
            "regional {} publication bytes exceeded",
            Engine::NAME,
        );
        let mut update = json!({
            "record_type":Engine::UPDATE,(Engine::ADMISSION_CLOCK):offered_at,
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
        if let Some(transition) = source_fit_work {
            update["source_fit_work"] = json!(transition);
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
            if let Some(expiry) = Engine::publication_expiry(product, &products)?
                && reading.monotonic >= expiry
                && lease_miss.is_none_or(|prior| expiry < prior.expiry_monotonic)
            {
                lease_miss = Some(PublicationLeaseMiss {
                    stage: PublicationLeaseStage::Admission,
                    expiry_monotonic: expiry,
                    observed_at: reading,
                });
            }
        }
        if let Some(miss) = lease_miss {
            let confirmed = self.heads.values().cloned().collect::<Vec<_>>();
            products = self.engine.recover_publication_lease(&confirmed, reading)?;
            ensure!(
                products
                    .iter()
                    .all(|product| !product.lifecycle.is_current())
                    && product_bytes(&products)? <= PRODUCTS_BYTES,
                "regional {} invalid publication lease recovery",
                Engine::NAME,
            );
            update["products"] = json!(products);
            update["publication_lease_missed"] = json!(miss);
        }
        update["processing_clock"] = json!(reading);
        ensure!(
            self.journal.try_emit(update),
            "regional {} journal admission failed",
            Engine::NAME,
        );
        self.admitted_products += u64::try_from(products.len())?;
        self.recovered_publication_leases += u64::from(lease_miss.is_some());
        let has_products = !products.is_empty();
        drop(admission);
        self.engine.admitted_batch(&products);
        for product in products {
            if product.lifecycle.is_current() {
                self.heads.insert(product.product_id.clone(), product);
            } else {
                self.heads.remove(&product.product_id);
            }
        }
        if has_products {
            self.engine.admitted(&self.heads);
        }
        Ok(())
    }

    fn run(mut self, inbox: &Inbox<Engine::Input>) -> Value {
        if let Err(error) = self.process(inbox) {
            self.status.fail(error.to_string());
        }
        self.engine.stopped();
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
        let mut result = json!({
            "processing":self.engine.summary(), "failure":self.status.failure().or(failure),
            "processed_batches":self.processed, "peak_dequeued_age_nanos":self.maximum_age,
            "journal_admitted_products":self.admitted_products,
            "last_admitted_heads_before_finalization":last_admitted_heads,
            "terminal_generated":terminal_generated, "warning_capability":false,
        });
        if self.recovered_publication_leases > 0 {
            result["recovered_publication_leases"] = json!(self.recovered_publication_leases);
        }
        if self.journal.seal(json!({
            "record_type":"finalization","processing_clock":reading,
            "products":terminal,"projection":result,"warning_capability":false,
        })) && let Some(products) = terminal
        {
            self.engine.terminal_admitted(&products);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eew_core::SystemClock;

    #[test]
    fn collection_closes_a_large_cut_and_keeps_the_following_input_in_order() -> Result<()> {
        let (offer, receiver) = mpsc::sync_channel(TASKS);
        let clock = SystemClock::new();
        let staging_bytes = Arc::new(Semaphore::new(INPUT_BYTES));
        let batch = |work, bytes| -> Result<_> {
            Ok(Batch {
                work,
                offered_at: clock.now()?,
                byte_permit: staging_bytes.clone().try_acquire_many_owned(bytes)?,
            })
        };
        let half = u32::try_from(PROJECTION_TARGET_BYTES / 2)?;
        offer.send(batch(1, half + 1)?)?;
        offer.send(batch(2, half)?)?;
        let first = collect_projection(batch(0, half)?, &receiver, Duration::from_millis(500));
        assert_eq!(
            first.iter().map(|item| item.work).collect::<Vec<_>>(),
            [0, 1]
        );
        assert_eq!(receiver.try_recv()?.work, 2);
        assert_eq!(
            staging_bytes.available_permits(),
            INPUT_BYTES - usize::try_from(half * 2 + 1)?
        );
        drop(first);
        assert_eq!(staging_bytes.available_permits(), INPUT_BYTES);
        Ok(())
    }

    #[test]
    fn collector_accepts_more_than_the_staging_queue_while_a_projection_is_held() -> Result<()> {
        let (offer, staging) = mpsc::sync_channel(TASKS);
        let status = Arc::new(Status::default());
        let cuts = start_projection_collector(staging, Duration::from_millis(500), status.clone())?;
        let bytes = Arc::new(Semaphore::new(64));
        let clock = SystemClock::new();
        let work = |ordinal| -> Result<_> {
            Ok(Batch {
                work: ordinal,
                offered_at: clock.now()?,
                byte_permit: bytes.clone().try_acquire_owned()?,
            })
        };
        offer.send(work(0)?)?;
        let first = cuts.recv_timeout(Duration::from_secs(5))?;
        assert_eq!(first.len(), 1);
        for ordinal in 1..=32 {
            offer.send(work(ordinal)?)?;
        }
        drop(offer);
        // The held first cut and the completed second cut still own each
        // original budget permit until the projector releases them.
        let second = cuts.recv_timeout(Duration::from_secs(5))?;
        assert_eq!(
            second.iter().map(|batch| batch.work).collect::<Vec<_>>(),
            (1..=32).collect::<Vec<_>>()
        );
        assert_eq!(bytes.available_permits(), 31);
        assert!(status.failure().is_none());
        Ok(())
    }
}
