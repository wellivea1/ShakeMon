//! Replay only a completed, admitted grid-to-policy history. The original
//! producer identity is an input to canonical serialization in temporary storage.
use super::{
    AuthorityClock, CutControl, DIRECTORY, MAX_CUTS, MAX_OBJECT, MAX_PUBLICATION, PolicyOrigin,
    Worker, digest,
};
use crate::development_regional::{
    Authority, JournalSummary, MAX_RESULT_BYTES, derived, journal_segments, nowcast,
};
use crate::{
    recorded_regional::{RECORDED_MODE, read_bounded},
    regional_policy_publication::{
        EPOCHED_OBSERVED_POLICY, GRID_INPUT_GAP_TRIGGER, GridInputGap, LEDGER_CONTINUATION_TRIGGER,
        LEGACY_OBSERVED_POLICY, PublicationEpochs, TERMINAL_PRUNE_TRIGGER,
        decision_ledger_predecessors, decision_ledger_root, validate_publication_epochs,
    },
};
use anyhow::{Context, Result, ensure};
use eew_backend::{
    decision::BackendDecision, live_station::motion::withdrawals, site::policy::HostObservedPolicy,
};
use eew_core::{Clock, ClockError, ClockReading, DecisionLifecycleRef};
use eew_domain::{ContentHash, EvidenceClass};
use eew_protocol::{OpaqueId, ProductEnvelope, ProductKind, Sha256Hex};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, VecDeque},
    fs,
    path::Path,
    sync::{Arc, Mutex},
};

#[derive(Deserialize)]
struct CompletedPolicy {
    accepted_batches: usize,
    processed_batches: usize,
    refused_batches: usize,
    #[serde(default)]
    discarded_accepted_batches: usize,
    #[serde(default)]
    omitted_grid_batches: usize,
    #[serde(default)]
    terminal_prunes: usize,
    #[serde(default)]
    ledger_continuations: usize,
    unprocessed_accepted_batches: usize,
    cuts: usize,
    decision_revisions: usize,
    last_cut_sha256: Sha256Hex,
    declaration_sha256: Option<Sha256Hex>,
    terminal: String,
    failure: Option<String>,
    warning_capability: bool,
}

#[derive(Deserialize)]
struct Declaration {
    schema_version: String,
    authority: String,
    started_at: ClockReading,
    original_config_sha256: Sha256Hex,
    publication_epochs: Option<PublicationEpochs>,
}

#[derive(Deserialize)]
struct OriginalCut {
    schema_version: String,
    ordinal: usize,
    trigger: String,
    grid_admission_clock: Option<ClockReading>,
    grid_input_gap: Option<GridInputGap>,
    terminal_prune: Option<DecisionLifecycleRef>,
    ledger_continuation: Option<u8>,
    evaluation_clock: ClockReading,
    decision_check_clock: ClockReading,
    acknowledgement_observed_clock: Option<ClockReading>,
}

struct Schedule {
    pending: VecDeque<(OriginalCut, ContentHash)>,
    times: Arc<ObservedClocks>,
    worker: Worker,
    grid_ordinal: u64,
    omitted_grids: usize,
    gap_end: Option<(u64, ClockReading)>,
}

#[derive(Default)]
struct ObservedClocks(Mutex<VecDeque<ClockReading>>);

impl ObservedClocks {
    fn supply(&self, times: impl IntoIterator<Item = ClockReading>) -> Result<()> {
        let mut queued = self.0.lock().map_err(|_| ClockError::Poisoned)?;
        ensure!(queued.is_empty(), "unconsumed policy clock readings");
        queued.extend(times);
        Ok(())
    }
}

impl Clock for ObservedClocks {
    fn now(&self) -> std::result::Result<ClockReading, ClockError> {
        self.0
            .lock()
            .map_err(|_| ClockError::Poisoned)?
            .pop_front()
            .ok_or(ClockError::Overflow)
    }
}

impl Schedule {
    fn run_cut(&mut self, trigger: &str, parents: &[ProductEnvelope]) -> Result<bool> {
        let (cut, expected) = self
            .pending
            .pop_front()
            .context("missing recorded policy cut")?;
        ensure!(
            cut.trigger == trigger
                && (trigger == "grid") == cut.grid_admission_clock.is_some()
                && (trigger == GRID_INPUT_GAP_TRIGGER) == cut.grid_input_gap.is_some()
                && (trigger == TERMINAL_PRUNE_TRIGGER) == cut.terminal_prune.is_some()
                && (trigger == LEDGER_CONTINUATION_TRIGGER) == cut.ledger_continuation.is_some(),
            "unexpected policy trigger or admission clock at cut {}",
            cut.ordinal
        );
        let control = if let Some(generation) = cut.ledger_continuation {
            ensure!(
                cut.terminal_prune.is_none() && cut.grid_input_gap.is_none(),
                "recorded decision ledger continuation carries another control"
            );
            Some(CutControl::LedgerContinuation(generation))
        } else if let Some(pruned) = cut.terminal_prune {
            ensure!(
                self.worker.terminal_at_capacity()? == Some(pruned),
                "recorded terminal prune does not match the oldest terminal decision at capacity"
            );
            Some(CutControl::TerminalPrune(pruned))
        } else {
            cut.grid_input_gap.map(CutControl::GridGap)
        };
        self.times.supply(
            [cut.evaluation_clock, cut.decision_check_clock]
                .into_iter()
                .chain(cut.acknowledgement_observed_clock),
        )?;
        let retry = self
            .worker
            .cut(trigger, parents, cut.grid_admission_clock, control)
            .with_context(|| format!("reproduce policy cut {}", cut.ordinal))?;
        self.times.supply([])?;
        ensure!(
            self.worker.previous.as_deref() == Some(expected.to_hex().as_str()),
            "regenerated policy cut {} differs from original",
            cut.ordinal
        );
        if !matches!(trigger, LEDGER_CONTINUATION_TRIGGER | "upstream_closed")
            && self
                .pending
                .front()
                .is_some_and(|(cut, _)| cut.trigger == LEDGER_CONTINUATION_TRIGGER)
        {
            self.run_cut(LEDGER_CONTINUATION_TRIGGER, &[])?;
        }
        Ok(retry)
    }

    fn run_expiries(&mut self) -> Result<()> {
        while let Some((cut, _)) = self.pending.front()
            && cut.trigger == "lease_expiry"
        {
            ensure!(
                self.worker.due(cut.evaluation_clock),
                "recorded expiry has no due lease"
            );
            self.run_cut("lease_expiry", &[])?;
        }
        Ok(())
    }

    fn run_batch(
        &mut self,
        parents: &[ProductEnvelope],
        grid_publication: ClockReading,
    ) -> Result<bool> {
        self.grid_ordinal = self
            .grid_ordinal
            .checked_add(1)
            .context("grid ordinal overflow")?;
        if self
            .gap_end
            .is_some_and(|(end, _)| self.grid_ordinal >= end)
        {
            self.gap_end = None;
        }
        if self.gap_end.is_none() {
            self.run_expiries()?;
            if let Some((cut, _)) = self.pending.front()
                && cut.trigger == GRID_INPUT_GAP_TRIGGER
            {
                let gap = cut
                    .grid_input_gap
                    .context("missing recorded observed-policy grid gap")?;
                ensure!(
                    gap.first_grid == self.grid_ordinal,
                    "observed-policy grid gap starts at the wrong input"
                );
                self.gap_end = Some((gap.end()?, cut.evaluation_clock));
                self.run_cut(GRID_INPUT_GAP_TRIGGER, &[])?;
            }
        }
        if let Some((_, evaluated)) = self.gap_end {
            ensure!(
                grid_publication.monotonic <= evaluated.monotonic,
                "omitted grid published after its policy gap"
            );
            self.omitted_grids += 1;
            return Ok(false);
        }
        if let Some((cut, _)) = self.pending.front()
            && cut.trigger == TERMINAL_PRUNE_TRIGGER
        {
            ensure!(
                grid_publication.monotonic <= cut.evaluation_clock.monotonic,
                "terminal prune predates its queued grid"
            );
            self.run_cut(TERMINAL_PRUNE_TRIGGER, &[])?;
        }
        let admission = self
            .pending
            .front()
            .and_then(|(cut, _)| cut.grid_admission_clock)
            .context("missing grid admission")?;
        ensure!(
            admission.monotonic >= grid_publication.monotonic,
            "grid admitted before publication"
        );
        if self.run_cut("grid", parents)? {
            ensure!(
                self.pending
                    .front()
                    .and_then(|(cut, _)| cut.grid_admission_clock)
                    == Some(admission),
                "expired decision reassessment refers to a different grid admission"
            );
            self.run_cut("grid", parents)?;
        }
        Ok(true)
    }
}

fn read_schedule(
    original: &Path,
    count: usize,
    epochs: Option<PublicationEpochs>,
) -> Result<VecDeque<(OriginalCut, ContentHash)>> {
    let maximum = epochs.map_or(MAX_CUTS as u64, PublicationEpochs::maximum_cuts);
    ensure!(
        (2..=maximum).contains(&(count as u64)),
        "invalid stopped policy cut count"
    );
    let mut cuts = VecDeque::with_capacity(count);
    let mut bytes = 0;
    let mut active = 0;
    for ordinal in 1..=count {
        let directory = if let Some(layout) = epochs {
            let index = layout.epoch_index(ordinal as u64);
            if index != active {
                active = index;
                bytes = 0;
            }
            PublicationEpochs::epoch_root(original, index)
        } else {
            original.to_path_buf()
        };
        let file = read_bounded(
            &directory.join(format!("cut-{ordinal:08}.json")),
            MAX_OBJECT,
        )?;
        bytes += file.len();
        ensure!(
            bytes <= MAX_PUBLICATION,
            "stopped policy cuts exceed publication limit"
        );
        let cut: OriginalCut = serde_json::from_slice(&file)
            .with_context(|| format!("read original measured clocks for cut {ordinal}"))?;
        ensure!(
            cut.schema_version == "eew.development-regional.observed-policy-cut/2"
                && cut.ordinal == ordinal,
            "unsupported or unordered policy cut {ordinal}"
        );
        cuts.push_back((cut, digest(&file)));
    }
    Ok(cuts)
}

fn replay_grids(
    root: &Path,
    journal: &JournalSummary,
    maximum_epochs: Option<u8>,
    expected_lease_misses: u64,
    schedule: &mut Schedule,
) -> Result<usize> {
    let mut header = false;
    let mut grouped_projection = false;
    let mut batches = 0;
    let mut lease_misses = 0_u64;
    let mut heads = BTreeMap::<OpaqueId, ProductEnvelope>::new();
    let storage = derived::journal_storage(0, maximum_epochs);
    let layout = maximum_epochs.map(nowcast::journal_layout);
    journal_segments::read_closed(
        &root.join(nowcast::JOURNAL_NAME),
        journal,
        derived::SEGMENT_BYTES,
        storage.encoding,
        maximum_epochs,
        |mut row| {
            if !header {
                ensure!(
                    row["record_type"] == "header" && row["warning_capability"] == false,
                    "invalid direct-motion journal header"
                );
                if let Some(layout) = &layout {
                    ensure!(
                        row["selection"]["journal"] == *layout,
                        "direct-motion journal header layout differs from result"
                    );
                }
                grouped_projection =
                    row["selection"]["projection_schedule"] == nowcast::PROJECTION_SCHEDULE;
                header = true;
                return Ok(());
            }
            ensure!(
                row["record_type"] == "native_direct_motion_update"
                    && row["warning_capability"] == false,
                "unexpected direct-motion update"
            );
            let products: Vec<ProductEnvelope> = serde_json::from_value(row["products"].take())?;
            if let Some(miss) = row.get("publication_lease_missed") {
                verify_publication_lease_miss(&row, miss, &products, &heads, grouped_projection)?;
                lease_misses += 1;
                if products.is_empty() {
                    return Ok(());
                }
            } else if products.is_empty() {
                return verify_input_only_projection(&row, grouped_projection);
            }
            for product in products {
                product.validate()?;
                ensure!(
                    product.product_kind == ProductKind::GroundMotionGrid,
                    "unexpected grid product kind"
                );
                if product.lifecycle.is_current() {
                    heads.insert(product.product_id.clone(), product);
                } else {
                    heads.remove(&product.product_id);
                }
            }
            ensure!(heads.len() <= 2, "regional policy grid head count exceeded");
            let publication: ClockReading = serde_json::from_value(row["processing_clock"].take())?;
            if schedule.run_batch(&heads.values().cloned().collect::<Vec<_>>(), publication)? {
                batches += 1;
            }
            Ok(())
        },
    )?;
    ensure!(header, "missing grid journal header");
    ensure!(
        lease_misses == expected_lease_misses,
        "direct-motion lease recovery count differs"
    );
    Ok(batches)
}

fn verify_publication_lease_miss(
    row: &Value,
    value: &Value,
    products: &[ProductEnvelope],
    heads: &BTreeMap<OpaqueId, ProductEnvelope>,
    grouped_projection: bool,
) -> Result<()> {
    let miss: derived::PublicationLeaseMiss = serde_json::from_value(value.clone())?;
    let checked: ClockReading = serde_json::from_value(row["grid_input_check_clock"].clone())?;
    let published: ClockReading = serde_json::from_value(row["processing_clock"].clone())?;
    ensure!(
        checked.monotonic < miss.expiry_monotonic
            && miss.expiry_monotonic <= miss.observed_at.monotonic
            && miss.observed_at.monotonic <= published.monotonic
            && (miss.stage != derived::PublicationLeaseStage::Admission
                || miss.observed_at == published),
        "invalid direct-motion lease recovery clocks"
    );
    if row.get("station_motion_input_batches").is_some() {
        verify_input_only_projection(row, grouped_projection)?;
    } else {
        let offered: Option<ClockReading> =
            serde_json::from_value(row["station_admission_clock"].clone())?;
        let input: Option<Sha256Hex> =
            serde_json::from_value(row["station_motion_batch_sha256"].clone())?;
        ensure!(
            offered.is_some() == input.is_some()
                && offered.is_none_or(|offered| offered.monotonic <= checked.monotonic)
                && (!grouped_projection || offered.is_none()),
            "invalid direct-motion lease recovery input"
        );
    }
    let confirmed = heads.values().cloned().collect::<Vec<_>>();
    let expected = withdrawals(&confirmed, published, nowcast::PUBLICATION_LEASE_REASON)?;
    ensure!(
        products == expected,
        "direct-motion lease recovery withdrawals differ"
    );
    Ok(())
}

fn verify_input_only_projection(row: &Value, grouped_projection: bool) -> Result<()> {
    ensure!(grouped_projection, "invalid updated grid batch size");
    let entries = row["station_motion_input_batches"]
        .as_array()
        .context("missing collected inputs")?;
    ensure!(
        (1..=derived::MAX_PROJECTION_BATCHES).contains(&entries.len()),
        "invalid collected input count"
    );
    let _: Sha256Hex = serde_json::from_value(row["station_motion_batch_sha256"].clone())?;
    let checked: ClockReading = serde_json::from_value(row["grid_input_check_clock"].clone())?;
    let published: ClockReading = serde_json::from_value(row["processing_clock"].clone())?;
    ensure!(
        checked.monotonic <= published.monotonic,
        "invalid collected input clocks"
    );
    let first: ClockReading = serde_json::from_value(row["station_admission_clock"].clone())?;
    for (ordinal, entry) in entries.iter().enumerate() {
        let batch: derived::ProjectionBatchIdentity = serde_json::from_value(entry.clone())?;
        ensure!(
            batch.offered_at.monotonic <= checked.monotonic
                && (ordinal != 0 || batch.offered_at == first),
            "invalid collected input clocks"
        );
    }
    Ok(())
}

fn compare_file(fresh: &Path, original: &Path, name: &str, maximum: usize) -> Result<()> {
    let produced = read_bounded(&fresh.join(name), maximum)?;
    let recorded = read_bounded(&original.join(name), maximum)?;
    ensure!(
        produced == recorded,
        "regenerated {name} differs from original"
    );
    Ok(())
}

/// Recreate the stopped producer's policy publication and ledger in temporary
/// storage using its pinned result, grid journal, original settings and clock readings.
pub async fn replay_observed_policy(result: &Path, expected: ContentHash) -> Result<Value> {
    let root = result.parent().context("missing regional run directory")?;
    let bytes = read_bounded(result, MAX_RESULT_BYTES)?;
    ensure!(
        digest(&bytes) == expected,
        "regional result SHA-256 differs"
    );
    let result: Value = serde_json::from_slice(&bytes)?;
    ensure!(
        matches!(
            result["schema_version"].as_str(),
            Some(
                "eew.development-regional.result/1"
                    | "eew.development-regional.result/2"
                    | "eew.development-regional.result/3"
                    | "eew.development-regional.result/4"
                    | "eew.development-regional.result/5"
            )
        ) && result["status"] == "stopped"
            && result["warning_capability"] == false,
        "expected a stopped experimental regional result"
    );
    ensure!(
        result
            .get("execution_mode")
            .is_none_or(|value| value == "development_regional_provider")
            && result
                .get("evidence_class")
                .is_none_or(|value| value == "component_only")
            && result
                .get("prospective_metrics_eligible")
                .is_none_or(|value| value == false),
        "conflicting regional development evidence provenance"
    );
    let completed: CompletedPolicy =
        serde_json::from_value(result["verified_observed_policy"].clone())?;
    ensure!(
        completed.terminal == "upstream_closed"
            && completed.failure.is_none()
            && !completed.warning_capability
            && completed.unprocessed_accepted_batches == 0
            && completed
                .processed_batches
                .checked_add(completed.discarded_accepted_batches)
                == Some(completed.accepted_batches)
            && completed
                .refused_batches
                .checked_add(completed.discarded_accepted_batches)
                == Some(completed.omitted_grid_batches)
            && result["verified_direct_motion"]["journal_terminal_state"] == "closed",
        "policy replay requires a closed, accounted grid history"
    );
    let direct_motion = &result["verified_direct_motion"];
    let journal: JournalSummary = serde_json::from_value(direct_motion["journal"].clone())?;
    let recovered_publication_leases = direct_motion
        .get("recovered_publication_leases")
        .map(|value| {
            value
                .as_u64()
                .context("invalid direct-motion lease recovery count")
        })
        .transpose()?
        .unwrap_or_default();
    let motion_epochs = direct_motion
        .get("journal_layout")
        .map(nowcast::journal_epochs)
        .transpose()?;
    let original = root.join(DIRECTORY);
    let declaration_bytes = read_bounded(&original.join("declaration.json"), MAX_OBJECT)?;
    let declared: Declaration = serde_json::from_slice(&declaration_bytes)?;
    ensure!(
        matches!(
            declared.schema_version.as_str(),
            LEGACY_OBSERVED_POLICY | EPOCHED_OBSERVED_POLICY
        ),
        "unsupported observed policy declaration"
    );
    let epochs = declared.publication_epochs;
    validate_publication_epochs(&declared.schema_version, epochs)?;
    let declaration_hash = epochs.map(|_| digest(&declaration_bytes));
    ensure!(
        completed.declaration_sha256.map(Sha256Hex::content_hash) == declaration_hash,
        "policy declaration differs from pinned result"
    );
    let config_id = declared.original_config_sha256.content_hash();
    let config = read_bounded(
        &original
            .join("content")
            .join(format!("{}.bin", config_id.to_hex())),
        MAX_OBJECT,
    )?;
    ensure!(
        digest(&config) == config_id,
        "original observed policy configuration differs"
    );
    let policy = HostObservedPolicy::new(&config, declared.started_at)?;

    let decisions = decision_ledger_root(&original, 0);
    let registration: Value = serde_json::from_slice(&read_bounded(
        &decisions.join("registration.json"),
        MAX_OBJECT,
    )?)?;
    let software: ContentHash =
        serde_json::from_value(registration["settings"]["producer"]["software_sha256"].clone())?;
    let startup: Value = serde_json::from_slice(&read_bounded(
        &decisions.join("ledger/commit-00000000000000000002.json"),
        MAX_OBJECT,
    )?)?;
    ensure!(
        startup["operation"]["kind"] == "recovery",
        "missing original policy startup recovery"
    );
    let startup_clock: ClockReading = serde_json::from_value(startup["operation"]["at"].clone())?;
    let times = Arc::new(ObservedClocks::default());
    times.supply([startup_clock])?;
    let clock = Arc::new(AuthorityClock {
        last: Mutex::new(Some(declared.started_at.monotonic)),
        inner: times.clone(),
        authority: Arc::new(Authority {
            stop: tokio::sync::watch::channel(false).0,
            failure: Mutex::default(),
            leases: Mutex::default(),
        }),
    });
    let pending = read_schedule(&original, completed.cuts, epochs)?;
    ensure!(
        pending.back().map(|(_, hash)| *hash) == Some(completed.last_cut_sha256.content_hash()),
        "terminal policy cut differs from pinned result"
    );
    let fresh = tempfile::tempdir()?;
    let origin = PolicyOrigin {
        authority: &declared.authority,
        original: &config,
        started: declared.started_at,
        software,
        epochs,
    };
    let (worker, _) = Worker::open(fresh.path(), 0, policy, origin, clock, Arc::default())?;
    let schedule = Schedule {
        pending,
        times,
        worker,
        grid_ordinal: 0,
        omitted_grids: 0,
        gap_end: None,
    };
    let root = root.to_path_buf();
    let (mut schedule, completed, comparison) = tokio::task::spawn_blocking(move || {
        let mut schedule = schedule;
        let comparison = compare_replay(
            &mut schedule,
            &root,
            &original,
            &journal,
            motion_epochs,
            recovered_publication_leases,
            &completed,
        );
        (schedule, completed, comparison)
    })
    .await?;
    let (batches, content_objects) = comparison?;
    let active = schedule
        .worker
        .decisions
        .take()
        .context("active decision ledger missing")?;
    let commits = active.head().sequence
        + schedule
            .worker
            .sealed_ledger_heads
            .iter()
            .map(|head| head.sequence)
            .sum::<u64>();
    let checkpoint = active.checkpoint_sha256();
    active.close().await?;
    let mut report = json!({
        "execution_mode":RECORDED_MODE, "evidence_class":EvidenceClass::ComponentOnly,
        "prospective_metrics_eligible":false,
        "result_sha256":expected.to_hex(), "original_producer_software_sha256":software.to_hex(),
        "grid_batches":batches, "policy_cuts":completed.cuts, "decision_revisions":completed.decision_revisions,
        "terminal_cut_sha256":completed.last_cut_sha256, "ledger_commits":commits,
        "checkpoint_sha256":checkpoint.to_hex(), "content_objects":content_objects,
        "qualification":"finite component replay from original journaled direct-motion grids and recorded host service clocks",
        "warning_capability":false
    });
    if completed.omitted_grid_batches > 0 {
        report["omitted_grid_batches"] = json!(completed.omitted_grid_batches);
    }
    if completed.terminal_prunes > 0 {
        report["terminal_prunes"] = json!(completed.terminal_prunes);
    }
    if completed.ledger_continuations > 0 {
        report["ledger_continuations"] = json!(completed.ledger_continuations);
    }
    if recovered_publication_leases > 0 {
        report["recovered_publication_leases"] = json!(recovered_publication_leases);
    }
    Ok(report)
}

fn compare_replay(
    schedule: &mut Schedule,
    root: &Path,
    original: &Path,
    journal: &JournalSummary,
    motion_epochs: Option<u8>,
    recovered_publication_leases: u64,
    completed: &CompletedPolicy,
) -> Result<(usize, usize)> {
    compare_file(
        &schedule.worker.publication.root,
        original,
        "declaration.json",
        MAX_OBJECT,
    )?;
    schedule.run_cut("started", &[])?;
    let batches = replay_grids(
        root,
        journal,
        motion_epochs,
        recovered_publication_leases,
        schedule,
    )?;
    schedule.run_expiries()?;
    schedule.run_cut("upstream_closed", &[])?;
    ensure!(
        schedule.pending.is_empty()
            && batches == completed.processed_batches
            && schedule.omitted_grids == completed.omitted_grid_batches
            && schedule
                .gap_end
                .is_none_or(|(end, _)| schedule.grid_ordinal == end - 1)
            && schedule.worker.revisions == completed.decision_revisions
            && schedule.worker.terminal_prunes == completed.terminal_prunes
            && schedule.worker.sealed_ledger_heads.len() == completed.ledger_continuations,
        "stopped policy accounting differs"
    );

    let worker = &schedule.worker;
    let active = worker.active_decisions()?;
    let generation = u8::try_from(worker.sealed_ledger_heads.len())?;
    let recorded = BackendDecision::read_snapshot_with_predecessors(
        decision_ledger_root(original, generation),
        active.registration_sha256(),
        active.head(),
        &decision_ledger_predecessors(original, generation),
    )?;
    ensure!(
        !recorded.has_retained_unacknowledged_tail()
            && !decision_ledger_root(original, generation + 1).exists(),
        "original decision ledger has an unacknowledged tail"
    );
    for (index, head) in worker
        .sealed_ledger_heads
        .iter()
        .copied()
        .chain(std::iter::once(active.head()))
        .enumerate()
    {
        let index = u8::try_from(index)?;
        let fresh = decision_ledger_root(&worker.publication.root, index);
        let old = decision_ledger_root(original, index);
        compare_file(&fresh, &old, "registration.json", MAX_OBJECT)?;
        if index < generation {
            compare_file(&fresh, &old, "ledger/continuation/seal.json", MAX_OBJECT)?;
        }
        for seq in 1..=head.sequence {
            compare_file(
                &fresh,
                &old,
                &format!("ledger/commit-{seq:020}.json"),
                MAX_OBJECT,
            )?;
            if seq > 1 {
                compare_file(
                    &fresh,
                    &old,
                    &format!("ack-{:04}.json", seq - 1),
                    MAX_OBJECT,
                )?;
            }
        }
    }
    let fresh = &worker.publication.root;
    let mut objects = compare_contents(fresh, original)?;
    if let Some(epochs) = &worker.epochs {
        let last = epochs.layout.epoch_index(completed.cuts as u64);
        for index in 0..=last {
            objects += compare_contents(
                &PublicationEpochs::epoch_root(fresh, index),
                &PublicationEpochs::epoch_root(original, index),
            )?;
        }
    }
    Ok((batches, objects))
}

fn compare_contents(fresh: &Path, original: &Path) -> Result<usize> {
    let mut count = 0;
    for file in fs::read_dir(fresh.join("content"))? {
        let name = file?.file_name();
        let name = name.to_str().context("invalid policy content name")?;
        compare_file(fresh, original, &format!("content/{name}"), MAX_OBJECT)?;
        count += 1;
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{verify_input_only_projection, verify_publication_lease_miss};
    use serde_json::json;

    #[test]
    fn stopped_grid_replay_checks_lease_expiry_and_original_batch_binding() {
        let mut row = json!({
            "station_admission_clock":{"monotonic":1,"utc":1},
            "grid_input_check_clock":{"monotonic":2,"utc":2},
            "processing_clock":{"monotonic":3,"utc":3},
            "station_motion_batch_sha256":"1".repeat(64),
        });
        let mut miss = json!({
            "stage":"admission",
            "expiry_monotonic":3,
            "observed_at":{"monotonic":3,"utc":3},
        });
        let heads = BTreeMap::new();
        assert!(verify_publication_lease_miss(&row, &miss, &[], &heads, false).is_ok());
        assert!(verify_publication_lease_miss(&row, &miss, &[], &heads, true).is_err());
        row["station_motion_input_batches"] = json!([{
            "offered_at":{"monotonic":1,"utc":1},"sha256":"2".repeat(64),
        }]);
        assert!(verify_publication_lease_miss(&row, &miss, &[], &heads, true).is_ok());
        miss["expiry_monotonic"] = json!(4);
        assert!(verify_publication_lease_miss(&row, &miss, &[], &heads, true).is_err());
        miss["expiry_monotonic"] = json!(3);
        row["processing_clock"] = json!({"monotonic":4,"utc":4});
        assert!(verify_publication_lease_miss(&row, &miss, &[], &heads, true).is_err());
        miss["stage"] = json!("computation");
        assert!(verify_publication_lease_miss(&row, &miss, &[], &heads, true).is_ok());
        miss["expiry_monotonic"] = json!(2);
        assert!(verify_publication_lease_miss(&row, &miss, &[], &heads, true).is_err());
    }

    #[test]
    fn stopped_grid_replay_accepts_only_attested_input_only_cuts() {
        let mut row = json!({
            "station_admission_clock":{"monotonic":1,"utc":1},
            "grid_input_check_clock":{"monotonic":2,"utc":2},
            "processing_clock":{"monotonic":3,"utc":3},
            "station_motion_batch_sha256":"1".repeat(64),
            "station_motion_input_batches":[{
                "offered_at":{"monotonic":1,"utc":1},
                "sha256":"2".repeat(64),
            }],
        });
        assert!(verify_input_only_projection(&row, false).is_err());
        assert!(verify_input_only_projection(&row, true).is_ok());
        row["station_motion_input_batches"][0]["offered_at"]["monotonic"] = json!(3);
        assert!(verify_input_only_projection(&row, true).is_err());
    }
}
