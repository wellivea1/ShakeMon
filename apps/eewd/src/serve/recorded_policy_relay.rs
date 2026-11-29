//! Read-only signed replay of the original recorded regional policy cuts.
//! Source processing time and current test-transport clocks have separate owners.

use anyhow::{Context, Result, ensure};
use eew_backend::{
    DEFAULT_MAX_FRAME_BYTES, read_frame,
    site::policy::{EVALUATIONS_SCHEMA, EvaluationHistory, PREVIEW_SCHEMA, PolicyPreview},
    write_frame,
};
use eew_core::{Clock, ClockReading, SystemClock};
use eew_protocol::{
    BackendMode, BackendPublication, Capabilities, ClockRunState, ClockState, DELTA_SCHEMA, Delta,
    HelloDirection, Lifecycle, Limits, LogicalMessage, OpaqueId, Operation, PROTOCOL_VERSION,
    ProductEnvelope, ProductKind, ProductStore, ProtocolTimestamp, Rate, RevisionJournal,
    SERVER_HELLO_SCHEMA, SNAPSHOT_SCHEMA, Sequence, ServerHello, Snapshot,
    signed::{DevelopmentSigner, SignedSender, SignedSessionRequest, signed_frame_limit},
};
use eewd::recorded_regional::MAX_OUTPUT_PARTS;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
    path::Path,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite},
    sync::Semaphore,
    task::JoinSet,
    time::{Instant, timeout},
};

const MAX_FILE: u64 = 64 * 1024 * 1024;
const MAX_LINE: u64 = 8 * 1024 * 1024;
const MAX_CUTS: usize = 4096;
const MAX_SEGMENTS: u64 = 64;
const MAX_SNAPSHOT_PRODUCT_BYTES: usize = 64 * 1024 * 1024;
const NOMINAL: &str = "eew.product.nominal-site-motion/1";
const IO_DEADLINE: Duration = Duration::from_secs(5);
const HEARTBEAT: Duration = Duration::from_secs(5);
const QUALIFICATION: &str = "experimental recorded regional policy replay; original decisions retain authored clocks; current signed local test transport uses unqualified host clocks; warning and protective-action capability disabled";
const ORIGINAL_RECEIPT_QUALIFICATION: &str = "experimental recorded regional policy replay on original host receipt and loss clocks; recorded UTC and current signed local test transport clocks are unqualified; warning and protective-action capability disabled";

struct Cut {
    clock: ClockReading,
    after: u64,
    sequence: Sequence,
    products: Vec<ProductLocation>,
}

#[derive(Clone, Copy)]
struct ProductLocation {
    row: usize,
    index: usize,
}

struct PolicyRow {
    input: usize,
    offset: u64,
    length: usize,
    sha256: [u8; 32],
}

#[derive(Default)]
struct RecordedProducts {
    // Retain open handles so replay follows the verified input even if its
    // path is replaced. The row digest detects writes through another handle.
    files: Vec<Mutex<File>>,
    rows: Vec<PolicyRow>,
}

impl RecordedProducts {
    fn read(&self, locations: &[ProductLocation]) -> Result<Vec<ProductEnvelope>> {
        let mut rows = BTreeMap::<usize, Vec<(usize, usize)>>::new();
        for (order, product) in locations.iter().enumerate() {
            rows.entry(product.row)
                .or_default()
                .push((order, product.index));
        }
        let mut ordered = vec![None; locations.len()];
        for (index, products) in rows {
            let row = &self.rows[index];
            let mut bytes = vec![0; row.length];
            {
                let mut file = self.files[row.input]
                    .lock()
                    .map_err(|_| anyhow::anyhow!("recorded policy input lock poisoned"))?;
                file.seek(SeekFrom::Start(row.offset))?;
                file.read_exact(&mut bytes)
                    .context("read pinned policy row")?;
            }
            ensure!(
                <[u8; 32]>::from(Sha256::digest(&bytes)) == row.sha256,
                "recorded policy row changed after verification"
            );
            #[derive(serde::Deserialize)]
            struct Batch {
                products: Vec<Option<ProductEnvelope>>,
            }
            let mut batch: Batch = serde_json::from_slice(&bytes)?;
            for (order, product) in products {
                ordered[order] = batch.products.get_mut(product).and_then(Option::take);
            }
        }
        ordered
            .into_iter()
            .collect::<Option<_>>()
            .context("missing pinned policy product")
    }
}
struct Timeline {
    cuts: Vec<Cut>,
    recorded: Arc<RecordedProducts>,
    instance: OpaqueId,
    epoch: OpaqueId,
    caps: Capabilities,
    original_receipts: bool,
    started: OnceLock<Instant>,
    clock: SystemClock,
}

fn number(row: &Value, field: &str) -> Result<u64> {
    row[field]
        .as_u64()
        .with_context(|| format!("missing recorded {field}"))
}

impl Timeline {
    fn load(inputs: &[String], instance_id: Option<&str>) -> Result<Self> {
        ensure!(
            (4..=2 * (MAX_OUTPUT_PARTS + 1)).contains(&inputs.len())
                && inputs.len().is_multiple_of(2),
            "supply original journal path/hash pairs followed by the finalization path/hash"
        );
        let instance = OpaqueId::new(
            "service_instance_id",
            instance_id.map_or_else(|| super::runtime_identity("policy-relay"), str::to_owned),
        )?;
        let mut hash = Sha256::new();
        hash.update(b"recorded-regional-policy-relay/1\0");
        for pair in inputs.chunks_exact(2) {
            let digest = &pair[1];
            ensure!(
                digest.len() == 64
                    && digest
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
                "invalid file SHA-256"
            );
            hash.update(digest.as_bytes());
        }
        let epoch = OpaqueId::new(
            "stream_epoch",
            format!("recorded-policy.{:x}", hash.finalize()),
        )?;
        let mut store =
            ProductStore::new(RevisionJournal::new(instance.clone(), epoch.clone(), 1)?);
        let mut cuts: Vec<Cut> = Vec::new();
        let mut recorded = RecordedProducts::default();
        let mut product_locations = BTreeMap::new();
        let mut declaration: Option<Value> = None;
        let mut original_receipts = false;
        let mut after = 0;
        let mut segment = 0;
        let mut segment_start = None;
        let mut rotated_output = None;
        let mut buffer = Vec::new();
        for (index, pair) in inputs.chunks_exact(2).enumerate() {
            let final_file = index + 1 == inputs.len() / 2;
            ensure!(
                !final_file || segment_start.is_none(),
                "recorded policy has an unfinished segment before finalization"
            );
            let file = File::open(&pair[0]).context("open pinned policy input")?;
            ensure!(
                file.metadata()?.is_file() && file.metadata()?.len() <= MAX_FILE,
                "regional input file exceeds the file bound or is not regular"
            );
            let mut input = BufReader::new(file);
            let mut digest = Sha256::new();
            let mut bytes = 0;
            let mut first = true;
            let mut terminal = false;
            loop {
                buffer.clear();
                let read = input
                    .by_ref()
                    .take(MAX_LINE + 1)
                    .read_until(b'\n', &mut buffer)?;
                if read == 0 {
                    break;
                }
                let offset = bytes;
                bytes += u64::try_from(read)?;
                ensure!(
                    bytes <= MAX_FILE
                        && u64::try_from(read)? <= MAX_LINE
                        && buffer.last() == Some(&b'\n')
                        && !terminal,
                    "invalid recorded line or trailing bytes"
                );
                digest.update(&buffer);
                let row: Value = serde_json::from_slice(&buffer)?;
                let kind = row["record_type"]
                    .as_str()
                    .context("missing recorded row type")?;
                if first && !final_file {
                    if segment_start.is_some() {
                        ensure!(
                            rotated_output == Some(true) && kind != "segment_header",
                            "invalid recorded policy segment continuation"
                        );
                    } else {
                        ensure!(
                            kind == "segment_header"
                                && row["schema_version"] == "eew.recorded-regional-series/1"
                                && segment < MAX_SEGMENTS
                                && number(&row, "segment")? == segment
                                && number(&row, "first_delivery_index")? == after
                                && row["warning_capability"] == false
                                && row["native_observed_policy"].is_object(),
                            "recorded policy segment identity/order/selection mismatch"
                        );
                        let selected = &row["native_observed_policy"];
                        if let Some(basis) = selected.get("clock_basis") {
                            let pin = selected["original_run_result_sha256"]
                                .as_str()
                                .context("missing original policy clock run digest")?;
                            eew_domain::ContentHash::from_hex(pin)?;
                            ensure!(
                                *basis == "original_receipt"
                                    && row["observed_loss_journal"]["run_result_sha256"] == pin,
                                "original policy clock run differs from the recorded loss journal"
                            );
                            original_receipts = true;
                        }
                        if let Some(previous) = &declaration {
                            ensure!(
                                previous == selected,
                                "recorded policy declaration changed between segments"
                            );
                        } else {
                            declaration = Some(selected.clone());
                        }
                        let rotated = match row.get("segmented_output") {
                            None => false,
                            Some(value) => {
                                ensure!(
                                    *value == true,
                                    "invalid recorded policy output declaration"
                                );
                                true
                            }
                        };
                        ensure!(
                            *rotated_output.get_or_insert(rotated) == rotated,
                            "recorded policy output declaration changed between segments"
                        );
                        segment_start = Some(after);
                    }
                }
                match kind {
                    "segment_header" => ensure!(first && !final_file, "unexpected segment header"),
                    "delivery" | "delivery_refused" => {
                        ensure!(!final_file, "delivery in finalization");
                        after += 1;
                    }
                    "native_observed_policy_update" => {
                        ensure!(
                            row["warning_capability"] == false
                                && number(&row, "after_delivery_count")? == after,
                            "policy disagrees with actual delivery prefix"
                        );
                        let clock: ClockReading =
                            serde_json::from_value(row["processing_clock"].clone())?;
                        ensure!(
                            cuts.last()
                                .is_none_or(|prior| prior.clock.monotonic <= clock.monotonic
                                    && (!original_receipts || prior.clock.utc <= clock.utc)),
                            "policy processing clock regressed"
                        );
                        let products: Vec<ProductEnvelope> =
                            serde_json::from_value(row["products"].clone())?;
                        ensure!(
                            !products.is_empty() && products.len() <= 32,
                            "invalid policy batch size"
                        );
                        ensure!(cuts.len() < MAX_CUTS, "recorded policy cut capacity");
                        let row = recorded.rows.len();
                        for (position, p) in products.into_iter().enumerate() {
                            ensure!(
                                matches!(
                                    (p.product_kind, p.payload_schema_version.as_str()),
                                    (
                                        ProductKind::ExperimentalDecision,
                                        PREVIEW_SCHEMA | EVALUATIONS_SCHEMA
                                    ) | (ProductKind::SiteImpact, NOMINAL)
                                ),
                                "unsupported product in recorded policy batch"
                            );
                            ensure!(
                                store.get(&p.product_id).is_some() || store.len() < 64,
                                "recorded policy head limit"
                            );
                            let op = match p.lifecycle {
                                Lifecycle::Active => Operation::Upsert,
                                Lifecycle::Final => Operation::Finalize,
                                Lifecycle::Cancelled => Operation::Cancel,
                                Lifecycle::Expired => Operation::Expire,
                            };
                            let id = p.product_id.clone();
                            store.apply(op, p)?;
                            product_locations.insert(
                                id,
                                ProductLocation {
                                    row,
                                    index: position,
                                },
                            );
                        }
                        let product_array_bytes = store.encoded_product_bytes() + store.len() + 1;
                        ensure!(
                            product_array_bytes <= MAX_SNAPSHOT_PRODUCT_BYTES,
                            "recorded policy snapshot exceeds its working set"
                        );
                        validate_policy(&store, clock, original_receipts)?;
                        let products = store
                            .products()
                            .iter()
                            .map(|product| product_locations[&product.product_id])
                            .collect();
                        recorded.rows.push(PolicyRow {
                            input: index,
                            offset,
                            length: read,
                            sha256: Sha256::digest(&buffer).into(),
                        });
                        cuts.push(Cut {
                            clock,
                            after,
                            sequence: store.sequence(),
                            products,
                        });
                    }
                    "segment_consumed" => {
                        ensure!(
                            !final_file && number(&row, "next_delivery_index")? == after,
                            "incomplete segment"
                        );
                        let first_delivery = segment_start
                            .take()
                            .context("missing recorded segment header")?;
                        ensure!(
                            number(&row, "deliveries")? == after - first_delivery,
                            "recorded segment delivery count mismatch"
                        );
                        segment += 1;
                        terminal = true;
                    }
                    "finalization" => {
                        ensure!(
                            final_file
                                && number(&row, "segments")? == segment
                                && number(&row, "deliveries")? == after
                                && row["schema_version"] == "eew.recorded-regional-series/1"
                                && row["experimental"] == true
                                && row["warning_capability"] == false
                                && row["native_observed_policy"].is_object(),
                            "incorrect regional policy finalization"
                        );
                        if rotated_output == Some(true) {
                            let supplied = inputs
                                .chunks_exact(2)
                                .take(index)
                                .map(|pair| &pair[1])
                                .collect::<Vec<_>>();
                            ensure!(
                                row["segment_output_part_sha256"]
                                    == serde_json::to_value(supplied)?,
                                "recorded policy part list differs from the finalization"
                            );
                        } else {
                            ensure!(
                                row.get("segment_output_part_sha256").is_none(),
                                "unexpected recorded policy output part list"
                            );
                        }
                        let policy = &row["native_observed_policy"];
                        ensure!(
                            policy.get("declaration") == declaration.as_ref()
                                && number(policy, "cuts")? == u64::try_from(cuts.len())?,
                            "finalization differs from original policy selection or update count"
                        );
                        terminal = true;
                    }
                    _ => {}
                }
                first = false;
            }
            ensure!(
                (terminal
                    || (!final_file
                        && !first
                        && rotated_output == Some(true)
                        && segment_start.is_some()))
                    && format!("{:x}", digest.finalize()) == pair[1],
                "incomplete input or recorded file SHA-256 mismatch"
            );
            recorded.files.push(Mutex::new(input.into_inner()));
        }
        ensure!(!cuts.is_empty(), "no recorded policy updates");
        let caps = Capabilities {
            protocol_versions: vec![PROTOCOL_VERSION.to_owned()],
            product_schema_versions: vec![
                NOMINAL.to_owned(),
                PREVIEW_SCHEMA.to_owned(),
                EVALUATIONS_SCHEMA.to_owned(),
            ],
            commands: Vec::new(),
            modes: vec![BackendMode::ArchiveReplay],
            limits: Limits {
                maximum_message_bytes: u64::from(DEFAULT_MAX_FRAME_BYTES),
                maximum_snapshot_products: 64,
                maximum_delta_changes: 32,
                maximum_waveform_viewport_samples: 1,
                journal_capacity: 1,
                maximum_monitored_sites: 1,
            },
        };
        Ok(Self {
            cuts,
            recorded: Arc::new(recorded),
            instance,
            epoch,
            caps,
            original_receipts,
            started: OnceLock::new(),
            clock: SystemClock::new(),
        })
    }
    fn offset(&self, index: usize) -> Duration {
        Duration::from_nanos(
            self.cuts[index].clock.monotonic.nanos() - self.cuts[0].clock.monotonic.nanos(),
        )
    }
    fn current(&self, start: Instant) -> usize {
        let elapsed = start.elapsed().as_nanos();
        self.cuts
            .partition_point(|cut| {
                u128::from(cut.clock.monotonic.nanos() - self.cuts[0].clock.monotonic.nanos())
                    <= elapsed
            })
            .saturating_sub(1)
    }
    async fn session<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        mut stream: S,
        signer: &DevelopmentSigner,
    ) -> Result<()> {
        let request: SignedSessionRequest = timeout(
            IO_DEADLINE,
            read_frame(&mut stream, DEFAULT_MAX_FRAME_BYTES),
        )
        .await??;
        request.validate()?;
        let selected = if let Some(requested) = &request.recorded_policy_start {
            ensure!(
                requested.stream_epoch == self.epoch,
                "requested recorded policy archive does not match the pinned stream epoch"
            );
            let index = usize::try_from(requested.cut)?;
            ensure!(
                index < self.cuts.len(),
                "requested recorded policy cut is out of range"
            );
            Some(index)
        } else {
            None
        };
        ensure!(
            request
                .hello
                .supported_protocol_versions
                .iter()
                .any(|p| p == PROTOCOL_VERSION),
            "receiver does not support logical /3"
        );
        let maximum = u32::try_from(
            request
                .hello
                .maximum_message_bytes
                .min(u64::from(DEFAULT_MAX_FRAME_BYTES)),
        )?;
        let mut sender = signer.session(request.session_nonce);
        let at = self.clock.now()?;
        let now = ProtocolTimestamp::from_utc(at.utc.utc());
        let hello = ServerHello {
            schema_version: SERVER_HELLO_SCHEMA.to_owned(),
            protocol_version: PROTOCOL_VERSION.to_owned(),
            direction: HelloDirection::ServerToClient,
            message_id: OpaqueId::new("message_id", "recorded-policy.hello")?,
            generated_utc: now,
            service_instance_id: self.instance.clone(),
            stream_epoch: self.epoch.clone(),
            mode: BackendMode::ArchiveReplay,
            build: super::development_producer()?.build,
            selected_protocol_version: PROTOCOL_VERSION.to_owned(),
            capabilities: self.caps.clone(),
            resnapshot_required: true,
        };
        hello.validate()?;
        send(
            &mut stream,
            &mut sender,
            LogicalMessage::ServerHello(Box::new(hello)),
            now,
            maximum,
        )
        .await?;
        let (start, mut index, origin) = if let Some(index) = selected {
            // Exact readers have their own playback origin. They retain the
            // original spacing and can start behind the shared live view.
            (Instant::now(), index, self.offset(index))
        } else {
            let mut first = false;
            let start = *self.started.get_or_init(|| {
                first = true;
                Instant::now()
            });
            (
                start,
                if first { 0 } else { self.current(start) },
                Duration::ZERO,
            )
        };
        let mut heartbeat = false;
        let mut ordinal = 0_u64;
        loop {
            let cut = &self.cuts[index];
            let products = if heartbeat {
                Vec::new()
            } else {
                let recorded = self.recorded.clone();
                let locations = cut.products.clone();
                tokio::task::spawn_blocking(move || recorded.read(&locations)).await??
            };
            let at = self.clock.now()?;
            let now = ProtocolTimestamp::from_utc(at.utc.utc());
            let publication = Some(BackendPublication::host_unqualified(now, at.monotonic));
            let audit = ProtocolTimestamp::from_utc(cut.clock.utc.utc());
            let clock = ClockState {
                state: ClockRunState::Paused,
                observed_at_utc: now,
                data_time_utc: Some(audit),
                replay_position_ns: Some(cut.clock.monotonic.nanos()),
                clock_uncertainty_ns: 0,
                rate: Rate::ORIGINAL,
            };
            ordinal += 1;
            let id = OpaqueId::new(
                "message_id",
                format!("policy.row.{index}.after.{}.message.{ordinal}", cut.after),
            )?;
            let message = if heartbeat {
                let delta = Delta {
                    schema_version: DELTA_SCHEMA.to_owned(),
                    protocol_version: PROTOCOL_VERSION.to_owned(),
                    message_id: id,
                    generated_utc: now,
                    backend_publication: publication,
                    service_instance_id: self.instance.clone(),
                    stream_epoch: self.epoch.clone(),
                    previous_sequence: cut.sequence,
                    sequence: cut.sequence,
                    clock,
                    coalesced: false,
                    coalesced_from_sequence: None,
                    changes: Vec::new(),
                };
                delta.validate(self.caps.limits)?;
                LogicalMessage::Delta(Box::new(delta))
            } else {
                let snapshot = Snapshot {
                    schema_version: SNAPSHOT_SCHEMA.to_owned(),
                    protocol_version: PROTOCOL_VERSION.to_owned(),
                    message_id: id,
                    generated_utc: now,
                    backend_publication: publication,
                    service_instance_id: self.instance.clone(),
                    stream_epoch: self.epoch.clone(),
                    mode: BackendMode::ArchiveReplay,
                    sequence: cut.sequence,
                    earliest_journal_sequence_available: cut.sequence,
                    clock,
                    capabilities: self.caps.clone(),
                    products,
                    qualification: Some(
                        if self.original_receipts {
                            ORIGINAL_RECEIPT_QUALIFICATION
                        } else {
                            QUALIFICATION
                        }
                        .to_owned(),
                    ),
                };
                snapshot.validate(self.caps.limits)?;
                LogicalMessage::Snapshot(Box::new(snapshot))
            };
            send(&mut stream, &mut sender, message, now, maximum).await?;
            if index + 1 == self.cuts.len() {
                return Ok(());
            }
            let relative_due = self.offset(index + 1) - origin;
            let due = start
                .checked_add(relative_due)
                .context("replay deadline overflow")?;
            let next = Instant::now() + HEARTBEAT;
            heartbeat = next < due;
            tokio::select! {
                ended = wait_for_observer_close(&mut stream) => return ended,
                () = tokio::time::sleep_until(next.min(due)) => {}
            }
            if !heartbeat {
                index += 1;
            }
        }
    }
}

fn validate_policy(
    store: &ProductStore,
    clock: ClockReading,
    original_receipts: bool,
) -> Result<()> {
    let mut previews = 0;
    for p in store
        .products()
        .into_iter()
        .filter(|p| p.payload_schema_version == PREVIEW_SCHEMA && p.lifecycle == Lifecycle::Active)
    {
        let preview: PolicyPreview = serde_json::from_value(p.payload.clone())?;
        ensure!(
            p.product_id.as_str() == preview.product_id
                && p.revision.get() == preview.revision
                && p.effective_utc.unix_nanos() == preview.evaluated_unix_nanos
                && p.created_utc == p.effective_utc
                && p.expiry_utc.is_none()
                && p.producer.configuration_sha256.to_hex() == preview.configuration_sha256,
            "original policy preview binding mismatch"
        );
        ensure!(
            preview.evaluated_replay_nanos == clock.monotonic.nanos()
                && preview.evaluated_unix_nanos == clock.utc.utc().unix_nanos(),
            "original policy and availability clocks disagree"
        );
        ensure!(
            preview.uses_original_receipt_clocks() == original_receipts,
            "original policy preview clock basis differs from the segment declaration"
        );
        let owner = preview.recorded_owner()?;
        if owner.is_some() {
            let suffix = preview
                .product_id
                .strip_prefix("site-policy-preview/")
                .context("recorded policy authority")?;
            let id = OpaqueId::new("history", format!("site-policy-evaluations/{suffix}"))?;
            EvaluationHistory::from_envelope(
                store
                    .get(&id)
                    .context("missing original evaluation history")?,
                &preview,
            )?;
        }
        previews += 1;
    }
    ensure!(previews != 0, "recorded batch lacks a policy preview");
    Ok(())
}

/// After the hello, an idle observer can only close its read-only session.
pub(super) async fn wait_for_observer_close<R: AsyncRead + Unpin>(stream: &mut R) -> Result<()> {
    let mut unexpected_input = [0];
    ensure!(
        stream.read(&mut unexpected_input).await? == 0,
        "unexpected input on the signed decision observer stream"
    );
    Ok(())
}

pub(super) async fn send<W: AsyncWrite + Unpin>(
    stream: &mut W,
    sender: &mut SignedSender,
    message: LogicalMessage,
    now: ProtocolTimestamp,
    maximum: u32,
) -> Result<()> {
    let signed = sender.sign(&message, now, maximum)?;
    timeout(
        IO_DEADLINE,
        write_frame(stream, &signed, signed_frame_limit(maximum)?),
    )
    .await??;
    Ok(())
}

pub(crate) async fn run(
    inputs: &[String],
    endpoint: &str,
    key: &Path,
    instance_id: Option<&str>,
) -> Result<()> {
    let timeline = Arc::new(Timeline::load(inputs, instance_id)?);
    let signer = super::load_development_signer(key)?;
    let mut bound = super::Endpoint::bind(endpoint)?;
    let maximum_clients = Arc::new(Semaphore::new(4));
    let mut clients = JoinSet::new();
    loop {
        tokio::select! {
            stop=tokio::signal::ctrl_c()=>{stop?;return Ok(());}
            Some(result)=clients.join_next(), if !clients.is_empty()=>{if let Err(error)=result{tracing::warn!(%error,"recorded policy receiver task ended");}}
            stream=bound.accept()=>{
                let stream=stream?;
                let Ok(permit)=maximum_clients.clone().try_acquire_owned() else {tracing::warn!("recorded policy receiver capacity");continue};
                let source=timeline.clone();let signing=signer.clone();
                clients.spawn(async move{let _permit=permit;if let Err(error)=source.session(stream,&signing).await{tracing::warn!(%error,"recorded policy transport ended");}});
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eew_backend::{client_hello, site::policy::RecordedObservedPolicy};
    use eew_domain::{MonotonicTimestamp, ServerReceiptTimestamp, UtcTimestamp};
    use eew_protocol::signed::{RecordedPolicyStart, SignedMessage};
    use ring::{rand::SystemRandom, signature::Ed25519KeyPair};
    use serde_json::json;

    fn write_input(path: &Path, rows: &[Value]) -> Result<Vec<String>> {
        let mut bytes = Vec::new();
        for row in rows {
            serde_json::to_writer(&mut bytes, row)?;
            bytes.push(b'\n');
        }
        std::fs::write(path, &bytes)?;
        Ok(vec![
            path.to_string_lossy().into_owned(),
            format!("{:x}", Sha256::digest(bytes)),
        ])
    }
    #[tokio::test]
    async fn relay_pins_original_cuts_and_releases_an_idle_receiver() -> Result<()> {
        let root = tempfile::tempdir()?;
        let utc = UtcTimestamp::from_unix_nanos(1_500_000_000_000_000_000)?;
        let reading = ClockReading {
            utc: ServerReceiptTimestamp::new(utc),
            monotonic: MonotonicTimestamp::from_nanos(0),
        };
        let time = ProtocolTimestamp::from_utc(utc);
        let cfg = serde_json::to_vec(&json!({
            "site":{"schema_version":eew_protocol::MONITORED_SITE_STATE_SCHEMA,"site_id":"test.origin","revision":1,
                "label":"Example","latitude_degrees":0.0,"longitude_degrees":0.0,"horizontal_uncertainty_metres":0.0,
                "location_source":"manual","acquired_utc":time,"persistence":"session_only","privacy":"private_local_exact",
                "active":true,"local_decision_profile_id":"test.profile","created_utc":time,"updated_utc":time},
            "policy":{"profiles":[{"policy_id":"test.profile","policy_class":"human","measure":"pga","rule":{"kind":"observed_finite_window"},
                "levels":[{"ordinal":1,"issue_score":0.1,"retain_score":0.08}],"maximum_lease_nanos":1_000_000_000}]},
            "evidence_class":"synthetic_fault_injection"}))?;
        let selected = json!({"authority":"test.relay","original_config_sha256":format!("{:x}",Sha256::digest(&cfg))});
        let mut policy = RecordedObservedPolicy::new(
            super::super::development_producer()?,
            &cfg,
            "test.relay",
            reading,
        )?;
        let products = policy.update(Vec::new(), reading)?;
        ensure!(!products.is_empty());
        let retained = products.last().context("no policy product")?;
        let mut segment = vec![
            json!({"record_type":"segment_header","schema_version":"eew.recorded-regional-series/1","segment":0,"first_delivery_index":0,
                "warning_capability":false,"native_observed_policy":selected}),
            json!({"record_type":"native_observed_policy_update","warning_capability":false,"processing_clock":reading,"after_delivery_count":0,
                "products":products}),
            json!({"record_type":"native_observed_policy_update","warning_capability":false,"processing_clock":reading,"after_delivery_count":0,
                "products":[retained]}),
            json!({"record_type":"segment_consumed","deliveries":0,"next_delivery_index":0}),
        ];
        let mut finalization = vec![
            json!({"record_type":"finalization","segments":1,"deliveries":0,"schema_version":"eew.recorded-regional-series/1",
            "experimental":true,"warning_capability":false,"native_observed_policy":{"declaration":selected,"cuts":2}}),
        ];
        let path = root.path().join("part.jsonl");
        let tail = root.path().join("finish.jsonl");
        let mut inputs = write_input(&path, &segment)?;
        inputs.extend(write_input(&tail, &finalization)?);
        let mut replay = Timeline::load(&inputs, None)?;
        assert_eq!(replay.cuts.len(), 2);
        assert_eq!(replay.cuts[0].clock, reading);
        assert_eq!(replay.cuts[0].after, 0);
        let expected: std::collections::BTreeMap<_, _> = products
            .into_iter()
            .map(|p| (p.product_id.clone(), p))
            .collect();
        for cut in &replay.cuts {
            let snapshot = replay.recorded.read(&cut.products)?;
            assert_eq!(snapshot.len(), expected.len());
            for p in snapshot {
                assert_eq!(expected.get(&p.product_id), Some(&p));
            }
        }
        let mut header = segment[0].clone();
        header["segmented_output"] = json!(true);
        let mut parts = write_input(&root.path().join("part-0.jsonl"), &[header])?;
        parts.extend(write_input(
            &root.path().join("part-1.jsonl"),
            &[json!({"record_type":"clock_advanced","processing_clock":reading})],
        )?);
        parts.extend(write_input(
            &root.path().join("part-2.jsonl"),
            &segment[1..],
        )?);
        let mut multipart_final = finalization.clone();
        multipart_final[0]["segment_output_part_sha256"] =
            json!(parts.iter().skip(1).step_by(2).collect::<Vec<_>>());
        parts.extend(write_input(
            &root.path().join("parts-final.jsonl"),
            &multipart_final,
        )?);
        let rotated = Timeline::load(&parts, None)?;
        assert_eq!(rotated.cuts.len(), replay.cuts.len());
        for (actual, legacy) in rotated.cuts.iter().zip(&replay.cuts) {
            assert_eq!(actual.clock, legacy.clock);
            assert_eq!(actual.sequence, legacy.sequence);
            assert_eq!(
                rotated.recorded.read(&actual.products)?,
                replay.recorded.read(&legacy.products)?
            );
        }
        // A missing non-policy file still breaks the authoritative file list.
        parts.drain(2..4);
        assert!(
            Timeline::load(&parts, None)
                .is_err_and(|error| error.to_string().contains("part list"))
        );

        let mut wrong = inputs.clone();
        wrong[1] = "0".repeat(64);
        assert!(Timeline::load(&wrong, None).is_err());
        wrong = inputs.clone();
        wrong.rotate_left(2);
        assert!(Timeline::load(&wrong, None).is_err());
        finalization[0]["native_observed_policy"]["cuts"] = json!(3);
        inputs.splice(2..4, write_input(&tail, &finalization)?);
        assert!(Timeline::load(&inputs, None).is_err());
        finalization[0]["native_observed_policy"]["cuts"] = json!(2);
        inputs.splice(2..4, write_input(&tail, &finalization)?);
        segment[1]["after_delivery_count"] = json!(1);
        inputs.splice(0..2, write_input(&path, &segment)?);
        assert!(Timeline::load(&inputs, None).is_err());
        let changed = replay.recorded.read(&replay.cuts[0].products);
        assert!(changed.is_err_and(|error| error.to_string().contains("row changed")));
        segment[1]["after_delivery_count"] = json!(0);
        let original_segment = segment.clone();
        segment[1]["products"]
            .as_array_mut()
            .context("products")?
            .retain(|p| p["payload_schema_version"] != EVALUATIONS_SCHEMA);
        inputs.splice(0..2, write_input(&path, &segment)?);
        assert!(Timeline::load(&inputs, None).is_err());
        write_input(&path, &original_segment)?;

        // Hold the session open after the first snapshot while the next cut
        // is still in the future.
        replay.cuts.truncate(1);
        replay.cuts.push(Cut {
            clock: ClockReading {
                monotonic: MonotonicTimestamp::from_nanos(60_000_000_000),
                ..reading
            },
            after: 0,
            sequence: replay.cuts[0].sequence.next().context("cut sequence")?,
            products: Vec::new(),
        });
        let key = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
            .map_err(|_| anyhow::anyhow!("generate authored replay key"))?;
        let signer = DevelopmentSigner::from_pkcs8(key.as_ref())?;
        let hello = client_hello(
            "authored.archive-receiver",
            super::super::development_producer()?.build,
            ProtocolTimestamp::from_utc(replay.clock.now()?.utc.utc()),
            u64::from(DEFAULT_MAX_FRAME_BYTES),
        )?;
        let request = SignedSessionRequest::new(hello)?;
        for (epoch, cut, failure) in [
            (
                OpaqueId::new("stream_epoch", "recorded-policy.wrong")?,
                0,
                "pinned stream epoch",
            ),
            (replay.epoch.clone(), 2, "cut is out of range"),
        ] {
            let mut invalid = request.clone();
            invalid.recorded_policy_start = Some(RecordedPolicyStart {
                stream_epoch: epoch,
                cut,
            });
            let (mut client, server) = tokio::io::duplex(4096);
            write_frame(&mut client, &invalid, DEFAULT_MAX_FRAME_BYTES).await?;
            assert!(
                replay
                    .session(server, &signer)
                    .await
                    .is_err_and(|error| error.to_string().contains(failure))
            );
            let mut byte = [0];
            assert_eq!(
                client.read(&mut byte).await?,
                0,
                "refused request sent a response"
            );
        }
        let (mut client, server) = tokio::io::duplex(32 * 1024);
        let worker = tokio::spawn(async move { replay.session(server, &signer).await });
        write_frame(&mut client, &request, DEFAULT_MAX_FRAME_BYTES).await?;
        let signed_limit = signed_frame_limit(DEFAULT_MAX_FRAME_BYTES)?;
        for _ in 0..2 {
            let _: SignedMessage =
                timeout(IO_DEADLINE, read_frame(&mut client, signed_limit)).await??;
        }
        drop(client);
        timeout(Duration::from_secs(1), worker)
            .await
            .context("idle archive receiver did not release its session")???;
        Ok(())
    }
}
