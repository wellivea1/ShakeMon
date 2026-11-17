//! Independent finite projection over motion admitted by the station journal.

use std::{
    collections::BTreeMap,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use eew_backend::live_station::nowcast::Publisher;
use eew_core::{Clock, ClockReading, DEVELOPMENT_CAPTURE_DRAIN_TIMEOUT};
use eew_domain::{ContentHash, MonotonicTimestamp};
use eew_protocol::{OpaqueId, ProducerIdentity, ProductEnvelope, ProductKind};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, oneshot, watch};

use super::{
    Authority, AuthorityClock, DirectMotionSelection, Journal, JournalStoragePolicy,
    JournalSummary, finish_journal, hash, journal_segments, start_selected_journal,
};

const TASKS: usize = 16;
const INPUT_BYTES: usize = 16 * 1024 * 1024;
const PRODUCTS_BYTES: usize = 4 * 1024 * 1024;
const SEGMENT_BYTES: usize = 8 * 1024 * 1024;
const MAX_AGE_NANOS: u64 = 2_000_000_000;
const POLL: Duration = Duration::from_millis(20);
const JOURNAL_NAME: &str = "regional-direct-motion.journal";
pub(super) const CONFIG_NAME: &str = "regional-direct-motion-config.json";

pub(super) fn declaration(selection: &DirectMotionSelection, bytes: &[u8]) -> Value {
    json!({
        "authority":selection.authority, "original_config_sha256":hash(bytes), "original_config":CONFIG_NAME,
        "maximum_cell_comparisons":selection.maximum_cell_comparisons,
        "input":"verified station motion admitted to the ordered regional journal",
        "pending_batches":TASKS,"in_flight_batches":1,
        "pending_and_in_flight_payload_bytes":INPUT_BYTES,"maximum_queue_age_nanos":MAX_AGE_NANOS,
        "journal":journal_segments::selection(JOURNAL_NAME, SEGMENT_BYTES),
        "warning_capability":false,
    })
}

#[derive(Default)]
struct Status {
    failure: Mutex<Option<String>>,
    accepted: AtomicU64,
    refused: AtomicU64,
}

impl Status {
    fn fail(&self, reason: impl Into<String>) {
        if let Ok(mut failure) = self.failure.lock() {
            failure.get_or_insert_with(|| reason.into());
        }
    }

    fn failure(&self) -> Option<String> {
        self.failure.lock().map_or_else(
            |_| Some("regional direct-motion admission state poisoned".to_owned()),
            |failure| failure.clone(),
        )
    }
}

struct Batch {
    products: Vec<ProductEnvelope>,
    offered_at: ClockReading,
    _bytes: OwnedSemaphorePermit,
}

#[derive(Clone)]
pub(super) struct Dispatch {
    sender: mpsc::SyncSender<Batch>,
    bytes: Arc<Semaphore>,
    status: Arc<Status>,
    clock: Arc<AuthorityClock>,
}

impl Dispatch {
    pub(super) fn offer(&self, products: &[ProductEnvelope]) {
        let motion = products
            .iter()
            .filter(|product| product.product_kind == ProductKind::StationGroundMotion);
        if motion.clone().next().is_none() {
            return;
        }
        if self.status.failure().is_some() {
            self.status.refused.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let result = (|| -> Result<()> {
            let offered_at = self.clock.now()?;
            let size = motion.clone().try_fold(0_usize, |total, product| {
                Ok::<_, serde_json::Error>(total.saturating_add(serde_json::to_vec(product)?.len()))
            })?;
            let bytes = self
                .bytes
                .clone()
                .try_acquire_many_owned(u32::try_from(size)?)
                .context("regional direct-motion pending bytes exceeded")?;
            self.sender
                .try_send(Batch {
                    products: motion.cloned().collect(),
                    offered_at,
                    _bytes: bytes,
                })
                .map_err(|error| match error {
                    mpsc::TrySendError::Full(_) => {
                        anyhow::anyhow!("regional direct-motion pending batches exceeded")
                    }
                    mpsc::TrySendError::Disconnected(_) => {
                        anyhow::anyhow!("regional direct-motion worker unavailable")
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

pub(super) struct Run {
    pub(super) dispatch: Dispatch,
    completed: oneshot::Receiver<Value>,
    writer: oneshot::Receiver<JournalSummary>,
    authority: Arc<Authority>,
}

impl Run {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn start(
        root: &Path,
        minimum_free_bytes: u64,
        producer: &ProducerIdentity,
        selection: &DirectMotionSelection,
        bytes: &[u8],
        started: ClockReading,
        motion_config: &str,
        clock: Arc<AuthorityClock>,
    ) -> Result<Self> {
        let run_id = ContentHash::from_bytes(
            Sha256::digest(serde_json::to_vec(&(
                "finite-regional-direct-motion/1",
                &selection.authority,
                started,
            ))?)
            .into(),
        );
        let publisher = Publisher::new_bounded_regional(
            producer,
            bytes,
            run_id,
            started.utc.utc(),
            motion_config,
            selection.maximum_cell_comparisons,
        )?;
        let (stop, _) = watch::channel(false);
        let authority = Arc::new(Authority {
            failure: Mutex::new(None),
            stop,
            leases: Mutex::new(Vec::new()),
        });
        let storage = JournalStoragePolicy {
            minimum_free_bytes,
            segment_bytes: Some(SEGMENT_BYTES),
        };
        let (journal, writer) = start_selected_journal(
            &root.join("regional-direct-motion.jsonl"),
            storage,
            authority.clone(),
            None,
        )?;
        let selection = declaration(selection, bytes);
        ensure!(
            journal.try_emit(json!({
                "record_type":"header","started_at":started,"selection":selection,
                "configuration_sha256":publisher.summary.configuration_sha256,
                "station_motion_configuration_sha256":motion_config,
                "data_age_qualified":false,"warning_capability":false,
            })),
            "regional direct-motion header admission failed"
        );
        let (sender, receiver) = mpsc::sync_channel(TASKS);
        let (complete, completed) = oneshot::channel();
        let status = Arc::new(Status::default());
        let worker = Worker {
            clock: clock.clone(),
            status: status.clone(),
            journal,
            publisher,
            heads: BTreeMap::new(),
            processed: 0,
            admitted_products: 0,
            maximum_age: 0,
        };
        thread::Builder::new()
            .name("eew-regional-direct-motion".to_owned())
            .spawn(move || {
                complete.send(worker.run(&receiver)).unwrap_or(());
            })?;
        Ok(Self {
            dispatch: Dispatch {
                sender,
                bytes: Arc::new(Semaphore::new(INPUT_BYTES)),
                status,
                clock,
            },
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
                status.fail("regional direct-motion worker outcome unknown");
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

struct Worker {
    clock: Arc<AuthorityClock>,
    status: Arc<Status>,
    journal: Journal,
    publisher: Publisher,
    heads: BTreeMap<OpaqueId, ProductEnvelope>,
    processed: u64,
    admitted_products: u64,
    maximum_age: u64,
}

impl Worker {
    fn process(&mut self, receiver: &mpsc::Receiver<Batch>) -> Result<()> {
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
            let reading = self.clock.now()?;
            if let Some(batch) = &next {
                let age = reading
                    .monotonic
                    .nanos()
                    .checked_sub(batch.offered_at.monotonic.nanos())
                    .context("regional direct-motion admission clock regressed")?;
                self.maximum_age = self.maximum_age.max(age);
                ensure!(
                    age < MAX_AGE_NANOS,
                    "regional direct-motion pending input too old"
                );
            }
            let inputs = next
                .as_ref()
                .map_or(&[][..], |batch| batch.products.as_slice());
            let products = self.publisher.update(inputs, self.clock.as_ref())?;
            self.publish(products, next.as_ref().map(|batch| batch.offered_at))?;
            self.processed += u64::from(next.is_some());
        }
    }

    fn publish(
        &mut self,
        products: Vec<ProductEnvelope>,
        offered_at: Option<ClockReading>,
    ) -> Result<()> {
        if products.is_empty() {
            return Ok(());
        }
        ensure!(
            serde_json::to_vec(&products)?.len() <= PRODUCTS_BYTES,
            "regional direct-motion publication bytes exceeded"
        );
        let mut update = json!({
            "record_type":"native_direct_motion_update","station_admission_clock":offered_at,
            "products":products,"warning_capability":false,
        });
        let admission = self
            .status
            .failure
            .lock()
            .map_err(|_| anyhow::anyhow!("regional direct-motion admission state poisoned"))?;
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
                "regional direct-motion publication missed its lease"
            );
        }
        update["processing_clock"] = json!(reading);
        ensure!(
            self.journal.try_emit(update),
            "regional direct-motion journal admission failed"
        );
        self.admitted_products += u64::try_from(products.len())?;
        for product in products {
            if product.lifecycle.is_current() {
                self.heads.insert(product.product_id.clone(), product);
            } else {
                self.heads.remove(&product.product_id);
            }
        }
        Ok(())
    }

    fn run(mut self, receiver: &mpsc::Receiver<Batch>) -> Value {
        if let Err(error) = self.process(receiver) {
            self.status.fail(error.to_string());
        }
        let reading = self.clock.now().ok();
        let failure = self
            .status
            .failure()
            .or_else(|| self.clock.authority.failure())
            .or_else(|| self.journal.authority.failure());
        let terminal = reading.and_then(|reading| {
            let heads = std::mem::take(&mut self.heads)
                .into_values()
                .collect::<Vec<_>>();
            self.publisher
                .withdraw_published(
                    &heads,
                    reading,
                    failure
                        .as_deref()
                        .unwrap_or("finite regional direct-motion run ended"),
                )
                .inspect_err(|error| self.status.fail(error.to_string()))
                .ok()
        });
        let terminal_generated = terminal.is_some();
        let result = json!({
            "processing":self.publisher.summary, "failure":self.status.failure().or(failure),
            "processed_batches":self.processed, "peak_dequeued_age_nanos":self.maximum_age,
            "journal_admitted_products":self.admitted_products,
            "terminal_generated":terminal_generated, "warning_capability":false,
        });
        self.journal.seal(json!({
            "record_type":"finalization","processing_clock":reading,
            "products":terminal,"projection":result,"warning_capability":false,
        }));
        result
    }
}
