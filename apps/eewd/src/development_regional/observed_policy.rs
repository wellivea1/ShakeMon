//! Finite, one-site diagnostic policy over original journal-admitted host-clock grids.
mod inbox;
mod replay;
#[cfg(test)]
mod tests;
pub(super) use inbox::Inbox;
pub use replay::replay_observed_policy;

use super::{AuthorityClock, derived};
use crate::{
    recorded_regional::read_bounded,
    regional_policy_publication::{
        EPOCHED_OBSERVED_POLICY, GRID_INPUT_GAP_TRIGGER, GridInputGap, LEDGER_CONTINUATION_TRIGGER,
        LEGACY_OBSERVED_POLICY, MAX_CUTS_PER_EPOCH, MAX_LIVE_LEDGER_GENERATION, PublicationEpochs,
        TERMINAL_PRUNE_TRIGGER, decision_ledger_predecessors, decision_ledger_root, recovery,
    },
};
use anyhow::{Context, Result, ensure};
use eew_backend::{
    decision::{BackendDecision, BackendDecisionSettings},
    site::policy::{
        HostAssessment, HostObservedPolicy,
        current::{
            CurrentSiteDecisionStatus, DirectMotionParent, RegionalDecisionSender,
            UnavailableReason, below_issue_threshold,
        },
    },
};
use eew_capture::ImmutableObjectWriter;
use eew_core::{
    Clock, ClockReading, DEVELOPMENT_CAPTURE_DRAIN_TIMEOUT, DecisionAction, DecisionBasis,
    DecisionDraft, DecisionLifecycleCommand, DecisionLifecycleLedgerHead,
    DecisionLifecycleProducer, DecisionLifecycleRecord, DecisionLifecycleRef,
};
use eew_domain::{ContentHash, DurationNanos, EvidenceClass, MonotonicTimestamp};
use eew_protocol::{BackendMode, ProductEnvelope};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use tokio::sync::oneshot;

const UPSTREAM_PENDING: u8 = 0;
const UPSTREAM_CLOSED: u8 = 1;
const UPSTREAM_LOST: u8 = 2;
const DIRECTORY: &str = "regional-observed-policy";
pub(super) const MAX_CUTS: usize = MAX_CUTS_PER_EPOCH as usize;
pub(super) const MAX_OBJECT: usize = 4 * 1024 * 1024;
pub(super) const MAX_CONTENT: usize = 4096;
pub(super) const MAX_PUBLICATION: usize = 64 * 1024 * 1024;

pub(super) fn digest(bytes: &[u8]) -> ContentHash {
    ContentHash::from_bytes(Sha256::digest(bytes).into())
}

pub(super) struct Publication {
    pub(super) root: PathBuf,
    content: PathBuf,
    known: BTreeSet<ContentHash>,
    pub(super) bytes: usize,
    minimum_free: u64,
}
impl Publication {
    pub(super) fn new(root: &Path, directory: &str, minimum_free: u64) -> Result<Self> {
        Self::create(root.join(directory), minimum_free)
    }

    fn create(root: PathBuf, minimum_free: u64) -> Result<Self> {
        fs::create_dir(&root)?;
        let content = root.join("content");
        fs::create_dir(&content)?;
        Ok(Self {
            root,
            content,
            known: BTreeSet::new(),
            bytes: 0,
            minimum_free,
        })
    }
    fn check_write(&self, length: usize) -> Result<usize> {
        let next = self
            .bytes
            .checked_add(length)
            .context("policy publication overflow")?;
        ensure!(
            length <= MAX_OBJECT && next <= MAX_PUBLICATION,
            "policy publication byte limit"
        );
        ensure!(
            fs4::available_space(&self.root)?
                >= self.minimum_free.saturating_add(u64::try_from(length)?),
            "policy free space floor"
        );
        Ok(next)
    }

    pub(super) fn write(&mut self, name: &str, data: &[u8], content: bool) -> Result<()> {
        let next = self.check_write(data.len())?;
        let mut object =
            ImmutableObjectWriter::create(if content { &self.content } else { &self.root }, name)?;
        object.write(data)?;
        object.promote()?;
        self.bytes = next;
        Ok(())
    }
    pub(super) fn retain(&mut self, data: &[u8]) -> Result<ContentHash> {
        ensure!(data.len() <= MAX_OBJECT, "policy content byte limit");
        let id = digest(data);
        let name = format!("{id}.bin");
        if self.known.contains(&id) {
            let path = self.content.join(name);
            ensure!(
                fs::symlink_metadata(&path)?.is_file() && read_bounded(&path, MAX_OBJECT)? == data,
                "policy content differs"
            );
        } else {
            ensure!(self.known.len() < MAX_CONTENT, "policy content count limit");
            self.write(&name, data, true)?;
            self.known.insert(id);
        }
        Ok(id)
    }
}

struct EpochWriter {
    layout: PublicationEpochs,
    active: Option<(u64, Publication)>,
    completed_bytes: usize,
}

impl EpochWriter {
    fn enter(&mut self, root: &Publication, ordinal: u64) -> Result<()> {
        let index = self.layout.epoch_index(ordinal);
        if self
            .active
            .as_ref()
            .is_some_and(|(current, _)| *current == index)
        {
            return Ok(());
        }
        let directory = PublicationEpochs::epoch_root(&root.root, index);
        let next = Publication::create(directory, root.minimum_free)?;
        if let Some((_, previous)) = self.active.replace((index, next)) {
            self.completed_bytes += previous.bytes;
        }
        Ok(())
    }

    fn bytes(&self) -> usize {
        self.completed_bytes + self.active.as_ref().map_or(0, |(_, store)| store.bytes)
    }
}

struct Worker {
    publication: Publication,
    _live_writer: std::fs::File,
    epochs: Option<EpochWriter>,
    policy: HostObservedPolicy,
    decisions: Option<BackendDecision>,
    sealed_ledger_heads: Vec<DecisionLifecycleLedgerHead>,
    clock: Arc<AuthorityClock>,
    authority: String,
    ordinal: usize,
    previous: Option<String>,
    last_parent: Option<ContentHash>,
    revisions: usize,
    processed_batches: u64,
    omitted_grid_batches: u64,
    terminal_prunes: usize,
    terminal: Arc<AtomicU8>,
    status: Arc<derived::Status>,
    view: Option<RegionalDecisionSender>,
}
#[derive(Clone, Copy)]
enum CutControl {
    GridGap(GridInputGap),
    TerminalPrune(DecisionLifecycleRef),
    LedgerContinuation(u8),
}

// The one-site observer holds at most 64 fixed-size records with one target
// and two evidence hashes apiece. Leave space for the ledger's two-copy check,
// the continuation seal and a final policy command.
const LEDGER_ROLLOVER_RESERVE: u64 = 1024 * 1024;

struct PolicyOrigin<'a> {
    authority: &'a str,
    original: &'a [u8],
    started: ClockReading,
    software: ContentHash,
    epochs: Option<PublicationEpochs>,
}

pub(super) struct Configuration {
    pub authority: String,
    pub original: Vec<u8>,
    pub policy: HostObservedPolicy,
    pub epochs: Option<PublicationEpochs>,
}

impl Worker {
    fn open(
        root: &Path,
        minimum_free: u64,
        policy: HostObservedPolicy,
        origin: PolicyOrigin<'_>,
        clock: Arc<AuthorityClock>,
        status: Arc<derived::Status>,
    ) -> Result<(Self, Value)> {
        let PolicyOrigin {
            authority,
            original,
            started,
            software,
            epochs,
        } = origin;
        let mut publication = Publication::new(root, DIRECTORY, minimum_free)?;
        let live_writer = recovery::reserve_live_writer(&publication.root)?;
        let config = publication.retain(original)?;
        ensure!(
            publication.retain(&serde_json::to_vec(policy.profile())?)? == policy.policy_sha256()
                && publication.retain(&serde_json::to_vec(policy.site())?)?
                    == policy.target().snapshot_sha256,
            "policy configuration identity differs"
        );
        let epoch = digest(&serde_json::to_vec(&(
            "finite-regional-observed-policy/1",
            authority,
            config,
            started,
        ))?);
        let decisions = BackendDecision::open_or_create(
            decision_ledger_root(&publication.root, 0),
            BackendDecisionSettings {
                evidence_class: EvidenceClass::ComponentOnly,
                producer: DecisionLifecycleProducer {
                    software_sha256: software,
                    configuration_sha256: config,
                },
                max_decisions: 64,
                max_targets: 1,
                max_evidence_refs: 2,
                max_event_refs: 1,
                max_commits: 1024,
                max_storage_bytes: 32 * 1024 * 1024,
            },
            digest(&serde_json::to_vec(&(
                "finite-regional-observed-owner/1",
                authority,
                epoch,
            ))?),
            epoch,
            clock.clone(),
        )?;
        let schema = if epochs.is_some() {
            EPOCHED_OBSERVED_POLICY
        } else {
            LEGACY_OBSERVED_POLICY
        };
        let maximum_cuts = epochs.map_or(MAX_CUTS as u64, PublicationEpochs::maximum_cuts);
        let mut declaration = json!({"schema_version":schema,"authority":authority,
            "original_config_sha256":config.to_hex(),"registration_sha256":decisions.registration_sha256().to_hex(),
            "started_at":started,"warning_capability":false,"maximum_cuts":maximum_cuts,"maximum_object_bytes":MAX_OBJECT,
            "maximum_content_objects":MAX_CONTENT,"maximum_publication_bytes":MAX_PUBLICATION});
        if let Some(layout) = epochs {
            declaration["publication_epochs"] = json!(layout);
        }
        publication.write(
            "declaration.json",
            &serde_json::to_vec(&declaration)?,
            false,
        )?;
        let worker = Worker {
            policy,
            publication,
            _live_writer: live_writer,
            epochs: epochs.map(|layout| EpochWriter {
                layout,
                active: None,
                completed_bytes: 0,
            }),
            decisions: Some(decisions),
            sealed_ledger_heads: Vec::new(),
            clock,
            authority: authority.to_owned(),
            ordinal: 0,
            previous: None,
            last_parent: None,
            revisions: 0,
            processed_batches: 0,
            omitted_grid_batches: 0,
            terminal_prunes: 0,
            terminal: Arc::new(AtomicU8::new(UPSTREAM_PENDING)),
            status,
            view: None,
        };
        Ok((worker, declaration))
    }

    fn cut_store(&mut self) -> &mut Publication {
        self.epochs
            .as_mut()
            .and_then(|writer| writer.active.as_mut())
            .map_or(&mut self.publication, |(_, store)| store)
    }

    fn live(&self) -> Option<&DecisionLifecycleRecord> {
        self.decisions
            .as_ref()?
            .records()
            .find(|record| !record.state.is_terminal())
    }
    fn upstream_lost(&self) -> bool {
        self.terminal.load(Ordering::Acquire) == UPSTREAM_LOST
            || self.status.failure().is_some()
            || self.clock.authority.failure().is_some()
    }
    fn due(&self, at: ClockReading) -> bool {
        self.live()
            .is_some_and(|record| record.expires_at_monotonic <= at.monotonic)
    }
    fn terminal_at_capacity(&self) -> Result<Option<DecisionLifecycleRef>> {
        let decisions = self.active_decisions()?;
        let mut records = decisions.records();
        if records.len() < decisions.settings().max_decisions {
            return Ok(None);
        }
        let terminal = records
            .find(|record| record.state.is_terminal())
            .context("no terminal observed decision at the working capacity")?;
        Ok(Some(terminal.identity))
    }

    fn active_decisions(&self) -> Result<&BackendDecision> {
        self.decisions
            .as_ref()
            .context("active decision ledger missing")
    }

    fn pending_ledger_continuation(&self) -> Result<Option<u8>> {
        if self.epochs.is_none() {
            return Ok(None);
        }
        let active = self.active_decisions()?;
        let settings = active.settings();
        let generation = u8::try_from(self.sealed_ledger_heads.len())?;
        if generation < MAX_LIVE_LEDGER_GENERATION
            && (active.head().sequence + 1 >= settings.max_commits as u64
                || active.ledger_stored_bytes() + LEDGER_ROLLOVER_RESERVE
                    >= settings.max_storage_bytes)
        {
            return Ok(Some(generation + 1));
        }
        Ok(None)
    }

    fn continue_ledger(&mut self, generation: u8) -> Result<()> {
        ensure!(
            self.pending_ledger_continuation()? == Some(generation),
            "decision ledger continuation differs from the next reserved segment"
        );
        let active = self
            .decisions
            .take()
            .context("active decision ledger missing")?;
        let head = active.head();
        let predecessors = decision_ledger_predecessors(&self.publication.root, generation - 1);
        let next = decision_ledger_root(&self.publication.root, generation);
        self.decisions = Some(active.continue_live(next, &predecessors)?);
        self.sealed_ledger_heads.push(head);
        Ok(())
    }

    fn cut(
        &mut self,
        trigger: &str,
        parents: &[ProductEnvelope],
        admitted: Option<ClockReading>,
        control: Option<CutControl>,
    ) -> Result<bool> {
        let ordinal = self.ordinal + 1;
        let maximum = self
            .epochs
            .as_ref()
            .map_or(MAX_CUTS as u64, |writer| writer.layout.maximum_cuts());
        ensure!(ordinal as u64 <= maximum, "policy cut limit");
        if let Some(epochs) = &mut self.epochs {
            epochs.enter(&self.publication, ordinal as u64)?;
        }
        let reading = self.clock.now()?;
        ensure!(
            admitted.is_none_or(|at| at.monotonic <= reading.monotonic),
            "policy admission clock moved backwards"
        );
        let (reference, evaluation) = self.policy.assess(parents, reading)?;
        let reference_hash = self.cut_store().retain(&serde_json::to_vec(&reference)?)?;
        ensure!(
            reference_hash == evaluation.reference_payload_sha256,
            "policy reference identity differs"
        );
        let mut evidence = vec![reference_hash];
        let mut view_parent = None;
        if let Some(id) = evaluation.parent_payload_sha256 {
            let mut found = false;
            for parent in parents {
                let bytes = serde_json::to_vec(&parent.payload)?;
                if digest(&bytes) == id {
                    self.cut_store().retain(&bytes)?;
                    if self.view.is_some() {
                        view_parent = Some(DirectMotionParent {
                            product_id: parent.product_id.clone(),
                            revision: parent.revision,
                            payload_sha256: id,
                        });
                    }
                    found = true;
                    break;
                }
            }
            ensure!(found, "policy original grid missing");
            evidence.push(id);
        }
        evidence.sort_unstable();
        evidence.dedup();
        let evaluation_hash = self.cut_store().retain(&serde_json::to_vec(&evaluation)?)?;
        let basis = DecisionBasis {
            policy_class: self.policy.profile().policy_class,
            policy_sha256: self.policy.policy_sha256(),
            evaluation_sha256: evaluation_hash,
            targets: vec![self.policy.target()],
            evidence_refs: evidence,
            event_refs: vec![],
        };
        if self.epochs.is_some() {
            self.cut_store().check_write(MAX_OBJECT)?;
        }
        let live = self.live().cloned();
        let level = self
            .policy
            .profile()
            .level_for(evaluation.score.value, live.as_ref().map(|r| r.level));
        let changed = evaluation.parent_payload_sha256 != self.last_parent;
        if trigger == "grid" && self.upstream_lost() {
            return Ok(false);
        }
        let (decision_check_clock, acknowledgement_observed_clock, revisions) =
            if let Some(CutControl::LedgerContinuation(generation)) = control {
                let at = self.clock.now()?;
                self.continue_ledger(generation)?;
                (at, Some(self.clock.now()?), Vec::new())
            } else {
                acknowledged(
                    self.decisions
                        .as_mut()
                        .context("active decision ledger missing")?,
                    self.clock.as_ref(),
                    |at| match control {
                        Some(CutControl::TerminalPrune(expected)) => {
                            Some(DecisionLifecycleCommand::PruneTerminal { expected })
                        }
                        _ => command(at, &evaluation, live.as_ref(), basis, level, changed),
                    },
                )?
            };
        // A previous episode can expire while this grid's evidence is on disk.
        // Publish that acknowledgement first, then reassess the still-unconsumed grid.
        let retry_grid = trigger == "grid"
            && changed
            && revisions.iter().any(|r| r.action == DecisionAction::Expire);
        if !matches!(
            trigger,
            "lease_expiry" | TERMINAL_PRUNE_TRIGGER | LEDGER_CONTINUATION_TRIGGER
        ) && !retry_grid
        {
            self.last_parent = evaluation.parent_payload_sha256;
        }
        let view = self.active_decisions()?.view(BackendMode::LiveShadow)?;
        ensure!(
            view.data.is_some(),
            "policy checkpoint exceeds publication bound"
        );
        let mut cut = json!({
            "schema_version":"eew.development-regional.observed-policy-cut/2","authority":self.authority,
            "ordinal":ordinal,"previous_cut_sha256":self.previous,"trigger":trigger,
            "grid_admission_clock":admitted,"evaluation_clock":reading,"policy_sha256":self.policy.policy_sha256().to_hex(),
            "decision_check_clock":decision_check_clock,"acknowledgement_observed_clock":acknowledgement_observed_clock,
            "evaluation_sha256":evaluation_hash.to_hex(),"reference_payload_sha256":reference_hash.to_hex(),
            "decision_view":view,"decision_revisions":revisions,"warning_capability":false
        });
        match control {
            Some(CutControl::GridGap(gap)) => {
                cut["grid_input_gap"] = serde_json::to_value(gap)?;
            }
            Some(CutControl::TerminalPrune(expected)) => {
                ensure!(
                    revisions.is_empty(),
                    "terminal prune produced a decision revision"
                );
                cut["terminal_prune"] = serde_json::to_value(expected)?;
            }
            Some(CutControl::LedgerContinuation(generation)) => {
                cut["ledger_continuation"] = json!(generation);
            }
            None => {}
        }
        let bytes = serde_json::to_vec(&cut)?;
        self.cut_store()
            .write(&format!("cut-{ordinal:08}.json"), &bytes, false)?;
        let cut_sha256 = digest(&bytes);
        self.previous = Some(cut_sha256.to_hex());
        self.ordinal = ordinal;
        self.revisions += revisions.len();
        self.terminal_prunes += usize::from(trigger == TERMINAL_PRUNE_TRIGGER);
        if let Some(view) = &self.view {
            if revisions.is_empty()
                && live.is_none()
                && matches!(trigger, "grid" | GRID_INPUT_GAP_TRIGGER)
            {
                let quiet = || {
                    let score = evaluation.score.value?;
                    let issue_score = self.policy.profile().levels.first()?.issue_score;
                    let valid_until_monotonic = evaluation.valid_until_monotonic?;
                    let valid_until_utc_nanos = evaluation.valid_until_utc_nanos?;
                    if trigger != "grid"
                        || level.is_some()
                        || evaluation.score.unavailable.is_some()
                        || !below_issue_threshold(score, issue_score)
                        || decision_check_clock.utc < evaluation.evaluated_at.utc
                        || decision_check_clock.monotonic >= valid_until_monotonic
                        || decision_check_clock.utc.utc().unix_nanos() >= valid_until_utc_nanos
                    {
                        return None;
                    }
                    Some(CurrentSiteDecisionStatus::EvaluatedBelowThreshold {
                        parent: view_parent.clone()?,
                        cut_sha256,
                        evaluation_sha256: evaluation_hash,
                        score,
                        issue_score,
                        evaluated_at: evaluation.evaluated_at,
                        valid_until_monotonic,
                        valid_until_utc_nanos,
                    })
                };
                view.offer_admitted(quiet().unwrap_or(CurrentSiteDecisionStatus::Unavailable {
                    reason: UnavailableReason::ParentUnavailable,
                }));
            }
            for record in revisions {
                let status = if record.state.is_terminal() {
                    CurrentSiteDecisionStatus::Terminal { record, cut_sha256 }
                } else if let (Some(parent), Some(deadline), Some(valid_until_utc_nanos)) = (
                    view_parent.clone(),
                    evaluation.valid_until_monotonic,
                    evaluation.valid_until_utc_nanos,
                ) && record.basis.evaluation_sha256 == evaluation_hash
                {
                    CurrentSiteDecisionStatus::Active {
                        valid_until_monotonic: deadline.min(record.expires_at_monotonic),
                        valid_until_utc_nanos,
                        record,
                        parent,
                        cut_sha256,
                    }
                } else {
                    view.fail();
                    break;
                };
                view.offer_admitted(status);
            }
        }
        Ok(retry_grid)
    }

    fn cut_and_continue(
        &mut self,
        trigger: &str,
        parents: &[ProductEnvelope],
        admitted: Option<ClockReading>,
        control: Option<CutControl>,
    ) -> Result<bool> {
        let ordinal = self.ordinal;
        let retry = self.cut(trigger, parents, admitted, control)?;
        if self.ordinal > ordinal
            && !matches!(trigger, "upstream_closed" | "upstream_lost")
            && let Some(generation) = self.pending_ledger_continuation()?
        {
            self.cut(
                LEDGER_CONTINUATION_TRIGGER,
                &[],
                None,
                Some(CutControl::LedgerContinuation(generation)),
            )?;
        }
        Ok(retry)
    }

    fn process(&mut self, inputs: &Inbox) -> Result<&'static str> {
        loop {
            let at = self.clock.now()?;
            if let Some(view) = &self.view {
                view.progress(at.monotonic);
            }
            if self.due(at) {
                self.cut_and_continue("lease_expiry", &[], None, None)?;
            }
            if self.upstream_lost() {
                self.cut("upstream_lost", &[], None, None)?;
                return Ok("upstream_lost");
            }
            // The coordinator sets the terminal reason after the upstream writer
            // finishes. Drain accepted work before publishing a normal closure.
            match inputs.receive(&self.terminal)? {
                inbox::Work::Grid(batch) => {
                    if let Some(terminal) = self.terminal_at_capacity()? {
                        self.cut_and_continue(
                            TERMINAL_PRUNE_TRIGGER,
                            &[],
                            None,
                            Some(CutControl::TerminalPrune(terminal)),
                        )?;
                    }
                    if self.cut_and_continue(
                        "grid",
                        &batch.parents,
                        Some(batch.offered_at),
                        None,
                    )? && !self.upstream_lost()
                    {
                        self.cut_and_continue(
                            "grid",
                            &batch.parents,
                            Some(batch.offered_at),
                            None,
                        )?;
                    }
                    if let Some(view) = &self.view {
                        view.progress(self.clock.now()?.monotonic);
                    }
                    self.processed_batches += 1;
                }
                inbox::Work::Gap(gap) => {
                    gap.end()?;
                    self.cut_and_continue(
                        GRID_INPUT_GAP_TRIGGER,
                        &[],
                        None,
                        Some(CutControl::GridGap(gap)),
                    )?;
                    if let Some(view) = &self.view {
                        view.progress(self.clock.now()?.monotonic);
                    }
                    self.omitted_grid_batches += gap.omitted_grids;
                }
                inbox::Work::Idle => {}
                inbox::Work::End => {
                    let trigger = if self.terminal.load(Ordering::Acquire) == UPSTREAM_CLOSED {
                        "upstream_closed"
                    } else {
                        "upstream_lost"
                    };
                    self.cut(trigger, &[], None, None)?;
                    return Ok(trigger);
                }
            }
        }
    }
}

pub(super) fn acknowledged(
    decisions: &mut BackendDecision,
    clock: &dyn Clock,
    prepare: impl FnOnce(ClockReading) -> Option<DecisionLifecycleCommand>,
) -> Result<(
    ClockReading,
    Option<ClockReading>,
    Vec<DecisionLifecycleRecord>,
)> {
    let mut checked = None;
    let submitted = decisions.submit_measured(|at| {
        checked = Some(at);
        prepare(at)
    })?;
    let checked = checked.context("policy decision clock unavailable")?;
    if !submitted {
        return Ok((checked, None, Vec::new()));
    }
    let deadline = Instant::now() + DEVELOPMENT_CAPTURE_DRAIN_TIMEOUT;
    loop {
        if let Some(receipt) = decisions.poll()? {
            return Ok((checked, Some(clock.now()?), receipt.revisions));
        }
        ensure!(
            Instant::now() < deadline,
            "policy acknowledgement outcome unknown"
        );
        thread::sleep(Duration::from_millis(1));
    }
}

fn command(
    at: ClockReading,
    evaluation: &HostAssessment,
    live: Option<&DecisionLifecycleRecord>,
    basis: DecisionBasis,
    level: Option<u16>,
    changed: bool,
) -> Option<DecisionLifecycleCommand> {
    policy_command(
        at,
        evaluation.evaluated_at,
        evaluation
            .valid_until_monotonic
            .zip(evaluation.valid_until_utc_nanos),
        live,
        basis,
        level,
        changed,
    )
}

pub(super) fn policy_command(
    at: ClockReading,
    evaluated_at: ClockReading,
    deadline: Option<(MonotonicTimestamp, i64)>,
    live: Option<&DecisionLifecycleRecord>,
    basis: DecisionBasis,
    level: Option<u16>,
    changed: bool,
) -> Option<DecisionLifecycleCommand> {
    if live.is_some_and(|r| at.monotonic >= r.expires_at_monotonic) {
        return Some(DecisionLifecycleCommand::ExpireDue);
    }
    let lease = deadline
        .and_then(|(mono, utc)| {
            if at.utc < evaluated_at.utc || at.monotonic < evaluated_at.monotonic {
                return None;
            }
            let monotonic_remaining = mono.nanos().checked_sub(at.monotonic.nanos())?;
            let utc_remaining = u64::try_from(utc.checked_sub(at.utc.utc().unix_nanos())?).ok()?;
            Some(monotonic_remaining.min(utc_remaining))
        })
        .filter(|n| *n > 0);
    let Some((level, nanos)) = level.zip(lease) else {
        return live.map(|r| DecisionLifecycleCommand::Cancel {
            expected: r.identity,
            basis,
        });
    };
    if !changed {
        return None;
    }
    let draft = DecisionDraft {
        basis,
        level,
        lease: DurationNanos::from_nanos(nanos),
    };
    Some(match live {
        None => DecisionLifecycleCommand::Issue(draft),
        Some(r) => DecisionLifecycleCommand::Revise {
            expected: r.identity,
            action: match level.cmp(&r.level) {
                std::cmp::Ordering::Greater => DecisionAction::Escalate,
                std::cmp::Ordering::Less => DecisionAction::Downgrade,
                std::cmp::Ordering::Equal => DecisionAction::Update,
            },
            draft,
        },
    })
}

pub(super) struct Run {
    pub(super) dispatch: Arc<Inbox>,
    terminal: Arc<AtomicU8>,
    done: oneshot::Receiver<Value>,
    pub declaration: Value,
}
impl Run {
    pub fn start(
        root: &Path,
        minimum_free: u64,
        configuration: Configuration,
        started: ClockReading,
        clock: Arc<AuthorityClock>,
        predecessor: Option<recovery::Predecessor>,
        decision_ready: Option<super::station_view::DecisionReady>,
    ) -> Result<Self> {
        let dispatch = Arc::new(Inbox::new(clock.clone()));
        let origin = PolicyOrigin {
            authority: &configuration.authority,
            original: &configuration.original,
            started,
            software: crate::current_binary_hash()?,
            epochs: configuration.epochs,
        };
        let software = origin.software;
        let (mut worker, declaration) = Worker::open(
            root,
            minimum_free,
            configuration.policy,
            origin,
            clock,
            dispatch.status.clone(),
        )?;
        if let Some(ready) = decision_ready {
            let (sender, receiver) =
                eew_backend::site::policy::current::regional_publication_channel(
                    &worker.policy,
                    worker.active_decisions()?.owner(),
                    started.monotonic,
                );
            worker.view = Some(sender);
            ready.send(Some(receiver)).unwrap_or(());
        }
        let terminal = worker.terminal.clone();
        let declaration_hash = configuration
            .epochs
            .map(|_| serde_json::to_vec(&declaration).map(|bytes| digest(&bytes)))
            .transpose()?;
        let recovery_hash = if let Some(predecessor) = &predecessor {
            ensure!(
                worker.active_decisions()?.owner().authority_sha256()
                    != predecessor.view.authority_sha256,
                "new policy run requires a distinct decision authority"
            );
            let retirement = predecessor.retire(
                &worker.publication.root,
                digest(&serde_json::to_vec(&declaration)?),
                minimum_free,
                software,
                worker.clock.clone(),
            )?;
            let bytes = serde_json::to_vec(&retirement)?;
            worker.publication.write(recovery::FILE, &bytes, false)?;
            Some(digest(&bytes))
        } else {
            None
        };
        worker.cut("started", &[], None, None)?;
        if let (Some(predecessor), Some(hash)) = (predecessor, recovery_hash) {
            predecessor.register_retirement(hash)?;
        }
        let (send, done) = oneshot::channel();
        let inputs = dispatch.clone();
        thread::Builder::new()
            .name("eew-regional-observed-policy".into())
            .spawn(move || {
                let outcome = worker.process(&inputs);
                if let Err(error) = &outcome {
                    // The run continues without a site decision until it ends.
                    tracing::warn!(%error, cuts = worker.ordinal, "observed site policy stopped");
                    worker.status.fail(error.to_string());
                    if let Some(view) = &worker.view {
                        view.fail();
                    }
                }
                let end = outcome.unwrap_or("unconfirmed");
                let bytes =
                    worker.publication.bytes + worker.epochs.as_ref().map_or(0, EpochWriter::bytes);
                let mut summary = json!({
                    "terminal": end, "failure": worker.status.failure(),
                    "cuts": worker.ordinal, "decision_revisions": worker.revisions,
                    "processed_batches": worker.processed_batches,
                    "last_cut_sha256": worker.previous, "publication_bytes": bytes,
                    "warning_capability": false
                });
                if worker.omitted_grid_batches > 0 {
                    summary["omitted_grid_batches"] = json!(worker.omitted_grid_batches);
                }
                if worker.terminal_prunes > 0 {
                    summary["terminal_prunes"] = json!(worker.terminal_prunes);
                }
                if !worker.sealed_ledger_heads.is_empty() {
                    summary["ledger_continuations"] = json!(worker.sealed_ledger_heads.len());
                }
                if let Some(hash) = recovery_hash {
                    summary["clock_recovery_sha256"] = json!(hash.to_hex());
                }
                if let Some(hash) = declaration_hash {
                    summary["declaration_sha256"] = json!(hash.to_hex());
                }
                send.send(summary).unwrap_or(());
            })?;
        Ok(Self {
            dispatch,
            terminal,
            done,
            declaration,
        })
    }
    pub async fn finish(mut self, closed: bool) -> Value {
        self.terminal.store(
            if closed {
                UPSTREAM_CLOSED
            } else {
                UPSTREAM_LOST
            },
            Ordering::Release,
        );
        let counts = self.dispatch.counts();
        self.dispatch.wake();
        match tokio::time::timeout(DEVELOPMENT_CAPTURE_DRAIN_TIMEOUT, &mut self.done).await {
            Ok(Ok(mut summary)) => {
                summary["accepted_batches"] = json!(counts.accepted);
                summary["refused_batches"] = json!(counts.refused);
                if counts.discarded_accepted > 0 {
                    summary["discarded_accepted_batches"] = json!(counts.discarded_accepted);
                }
                summary["unprocessed_accepted_batches"] =
                    json!(summary["processed_batches"].as_u64().map(|n| {
                        counts
                            .accepted
                            .saturating_sub(n + counts.discarded_accepted)
                    }));
                summary
            }
            _ => {
                json!({"terminal":"unconfirmed","failure":"policy completion outcome unknown","warning_capability":false})
            }
        }
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        if self
            .terminal
            .compare_exchange(
                UPSTREAM_PENDING,
                UPSTREAM_LOST,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
        {
            self.dispatch.wake();
        }
    }
}
