//! Registered decision ownership, separate from events, policy evaluation and
//! delivery. Immutable commits and acknowledgement records precede cache adoption.

use eew_capture::ImmutableObjectWriter;
pub use eew_core::DecisionLifecycleRecord;
use eew_core::{
    Clock, ClockReading, DecisionLifecycleCommand, DecisionLifecycleCommitReceipt,
    DecisionLifecycleLedger, DecisionLifecycleLedgerConfig, DecisionLifecycleLedgerError,
    DecisionLifecycleLedgerHead, DecisionLifecycleLedgerLimits, DecisionLifecycleLedgerSnapshot,
    DecisionLifecycleLedgerWorker, DecisionLifecycleLimits, DecisionLifecycleOwner,
    DecisionLifecycleProducer, DecisionLifecycleRef,
};
use eew_domain::{ContentHash, EvidenceClass};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::sync::oneshot;

mod continuation;
mod publication_recovery;
mod view;
pub use view::{
    DECISION_VIEW_SCHEMA, DecisionView, DecisionViewData, DecisionViewScope,
    REGIONAL_CLOCK_RECOVERY_LINEAGE, REGIONAL_CLOCK_RECOVERY_REASON,
    REGIONAL_DECISION_EPOCH_PREFIX, REGIONAL_DECISION_HEARTBEAT_INTERVAL,
    REGIONAL_SUCCESSOR_LINEAGE, is_regional_clock_recovery, regional_decision_declaration,
    regional_successor_declaration,
};

pub const CONDITIONAL_SOURCE_DECLARATION_SCHEMA: &str =
    "eew.development-regional.conditional-source-policy/1";
pub const CONDITIONAL_SOURCE_CUT_SCHEMA: &str =
    "eew.development-regional.conditional-source-policy-cut/1";
pub const CONDITIONAL_SOURCE_EVENT_DECLARATION_SCHEMA: &str =
    "eew.development-regional.conditional-source-policy/2";
pub const CONDITIONAL_SOURCE_EVENT_CUT_SCHEMA: &str =
    "eew.development-regional.conditional-source-policy-cut/2";
pub const CONDITIONAL_SOURCE_CONTROL_SCHEMA: &str =
    "eew.regional-conditional-source-policy-control/1";

#[cfg(test)]
pub(crate) mod tests;

pub const BACKEND_DECISION_REGISTRATION_SCHEMA: &str = "eew.backend-decision.registration/1";
pub const BACKEND_DECISION_CONTINUATION_SCHEMA: &str = "eew.backend-decision.registration/2";
const ACK_SCHEMA: &str = "eew.backend-decision.acknowledgement/1";
const MAX_CONTROL_BYTES: u64 = 16_384;
const MAX_CONTROL_TEMPORARIES: usize = 16;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BackendDecisionSettings {
    pub evidence_class: EvidenceClass,
    pub producer: DecisionLifecycleProducer,
    pub max_decisions: usize,
    pub max_targets: usize,
    pub max_evidence_refs: usize,
    pub max_event_refs: usize,
    pub max_commits: usize,
    /// Ledger quota; control history has separate count/per-object bounds.
    pub max_storage_bytes: u64,
}
impl BackendDecisionSettings {
    fn config(
        &self,
        authority: ContentHash,
    ) -> Result<DecisionLifecycleLedgerConfig, DecisionLifecycleLedgerError> {
        Ok(DecisionLifecycleLedgerConfig {
            authority_sha256: authority,
            evidence_class: self.evidence_class,
            producer: self.producer,
            lifecycle_limits: DecisionLifecycleLimits::new(
                self.max_decisions,
                self.max_targets,
                self.max_evidence_refs,
                self.max_event_refs,
            )?,
            storage_limits: DecisionLifecycleLedgerLimits::new(
                self.max_commits,
                self.max_storage_bytes,
            )?,
        })
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Registration {
    schema_version: String,
    authority_sha256: ContentHash,
    genesis_epoch_sha256: ContentHash,
    settings: BackendDecisionSettings,
    genesis: DecisionLifecycleLedgerHead,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    continuation: Option<continuation::Predecessor>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Acknowledgement {
    schema_version: String,
    ordinal: usize,
    previous_head: DecisionLifecycleLedgerHead,
    head: DecisionLifecycleLedgerHead,
}

#[derive(Debug, thiserror::Error)]
pub enum BackendDecisionError {
    #[error("backend decision storage: {0}")]
    Ledger(#[from] DecisionLifecycleLedgerError),
    #[error("backend decision control record is invalid")]
    InvalidControl,
    #[error("backend decision request is already pending")]
    Busy,
    #[error("backend decision needs verified reopen")]
    NeedsRecovery,
    #[error("backend decision worker stopped before acknowledgement")]
    Closed,
    #[error("backend decision is not configured for the current mode")]
    ModeMismatch,
    #[error("backend decision publication: {reason}")]
    Publication { reason: String },
}
fn storage_io(operation: &'static str, source: std::io::Error) -> DecisionLifecycleLedgerError {
    DecisionLifecycleLedgerError::Io { operation, source }
}
fn control_hash(bytes: &[u8]) -> ContentHash {
    ContentHash::from_bytes(Sha256::digest(bytes).into())
}
fn read_control(path: &Path) -> Result<Vec<u8>, BackendDecisionError> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|source| storage_io("inspect decision control", source))?;
    if !metadata.file_type().is_file() || metadata.len() > MAX_CONTROL_BYTES {
        return Err(BackendDecisionError::InvalidControl);
    }
    let mut bytes = Vec::new();
    File::open(path)
        .map_err(|source| storage_io("open decision control", source))?
        .take(MAX_CONTROL_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|source| storage_io("read decision control", source))?;
    if bytes.len() as u64 > MAX_CONTROL_BYTES {
        return Err(BackendDecisionError::InvalidControl);
    }
    Ok(bytes)
}
fn write_control(
    root: &Path,
    name: &str,
    bytes: &[u8],
) -> Result<(), DecisionLifecycleLedgerError> {
    if bytes.len() as u64 > MAX_CONTROL_BYTES {
        return Err(DecisionLifecycleLedgerError::Capacity);
    }
    let mut writer = ImmutableObjectWriter::create(root, name)?;
    writer.write(bytes)?;
    writer.promote()?;
    Ok(())
}
fn resolve_root(root: &Path) -> Result<PathBuf, BackendDecisionError> {
    let metadata =
        fs::symlink_metadata(root).map_err(|source| storage_io("inspect decision root", source))?;
    if !metadata.file_type().is_dir() {
        return Err(BackendDecisionError::InvalidControl);
    }
    root.canonicalize()
        .map_err(|source| storage_io("resolve decision root", source).into())
}
fn read_registration(root: &Path) -> Result<Registration, BackendDecisionError> {
    let bytes = read_control(&root.join("registration.json"))?;
    let registration: Registration =
        serde_json::from_slice(&bytes).map_err(|_| BackendDecisionError::InvalidControl)?;
    if serde_json::to_vec(&registration).map_err(|_| BackendDecisionError::InvalidControl)? != bytes
        || match (
            &registration.continuation,
            registration.schema_version.as_str(),
        ) {
            (None, BACKEND_DECISION_REGISTRATION_SCHEMA) => {
                registration.genesis
                    != DecisionLifecycleLedger::expected_genesis_head(
                        registration
                            .settings
                            .config(registration.authority_sha256)?,
                        registration.genesis_epoch_sha256,
                    )?
            }
            (Some(previous), BACKEND_DECISION_CONTINUATION_SCHEMA) => {
                let _bounded = registration
                    .settings
                    .config(registration.authority_sha256)?;
                registration.genesis.sequence != 1
                    || previous.generation == 0
                    || previous.generation >= eew_core::MAX_DECISION_LIFECYCLE_JOURNALS
            }
            _ => true,
        }
    {
        return Err(BackendDecisionError::InvalidControl);
    }
    Ok(registration)
}

/// Retains hashes of every acknowledgement, so a later write cannot silently
/// adopt deletion or alteration of an earlier control record.
struct AnchorStore {
    root: PathBuf,
    registration_sha256: ContentHash,
    registration: Registration,
    head: DecisionLifecycleLedgerHead,
    acknowledgements: Vec<ContentHash>,
    temporaries: usize,
}
fn read_anchors(
    root: &Path,
    registration: &Registration,
    required_head: Option<DecisionLifecycleLedgerHead>,
) -> Result<(AnchorStore, Vec<DecisionLifecycleLedgerHead>), BackendDecisionError> {
    let mut files = Vec::new();
    let mut temporaries = 0;
    for (index, entry) in fs::read_dir(root)
        .map_err(|source| storage_io("read decision control inventory", source))?
        .enumerate()
    {
        if index >= registration.settings.max_commits + MAX_CONTROL_TEMPORARIES + 2 {
            return Err(BackendDecisionError::InvalidControl);
        }
        let entry = entry.map_err(|source| storage_io("read decision control entry", source))?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| BackendDecisionError::InvalidControl)?;
        if name == "registration.json" {
            continue;
        }
        if name == "ledger" {
            let _bound = resolve_root(&entry.path())?;
        } else if name.starts_with("ack-") && name.ends_with(".json") {
            files.push(name);
            if files.len() > registration.settings.max_commits {
                return Err(BackendDecisionError::InvalidControl);
            }
        } else if name.starts_with(".eew-object-") && name.ends_with(".tmp") {
            temporaries += 1;
            if temporaries > MAX_CONTROL_TEMPORARIES {
                return Err(BackendDecisionError::InvalidControl);
            }
            let _retained = read_control(&entry.path())?;
        } else {
            return Err(BackendDecisionError::InvalidControl);
        }
    }
    files.sort_unstable();
    let mut store = AnchorStore {
        root: root.to_owned(),
        registration_sha256: control_hash(
            &serde_json::to_vec(registration).map_err(DecisionLifecycleLedgerError::from)?,
        ),
        registration: registration.clone(),
        head: registration.genesis,
        acknowledgements: Vec::with_capacity(files.len()),
        temporaries,
    };
    let mut anchor_seen = required_head.is_none_or(|head| head == store.head);
    let mut heads = vec![store.head];
    for name in files {
        let bytes = read_control(&root.join(&name))?;
        let ack: Acknowledgement =
            serde_json::from_slice(&bytes).map_err(|_| BackendDecisionError::InvalidControl)?;
        let ordinal = store.acknowledgements.len() + 1;
        if serde_json::to_vec(&ack).map_err(|_| BackendDecisionError::InvalidControl)? != bytes
            || ack.schema_version != ACK_SCHEMA
            || ack.ordinal != ordinal
            || name != format!("ack-{ordinal:04}.json")
            || ack.previous_head != store.head
            || ack.head.sequence <= store.head.sequence
        {
            return Err(BackendDecisionError::InvalidControl);
        }
        store.head = ack.head;
        store.acknowledgements.push(control_hash(&bytes));
        heads.push(store.head);
        anchor_seen |= required_head == Some(store.head);
    }
    if !anchor_seen {
        return Err(BackendDecisionError::InvalidControl);
    }
    Ok((store, heads))
}
impl AnchorStore {
    fn check_retained(&self) -> Result<usize, BackendDecisionError> {
        if control_hash(&read_control(&self.root.join("registration.json"))?)
            != self.registration_sha256
        {
            return Err(BackendDecisionError::InvalidControl);
        }
        let (checked, _) = read_anchors(&self.root, &self.registration, None)?;
        if checked.head != self.head || checked.acknowledgements != self.acknowledgements {
            return Err(BackendDecisionError::InvalidControl);
        }
        Ok(checked.temporaries)
    }
    fn acknowledge(
        &mut self,
        head: DecisionLifecycleLedgerHead,
    ) -> Result<(), DecisionLifecycleLedgerError> {
        let temporaries = self
            .check_retained()
            .map_err(|_| DecisionLifecycleLedgerError::Integrity)?;
        if head == self.head {
            return Ok(());
        }
        if head.sequence <= self.head.sequence {
            return Err(DecisionLifecycleLedgerError::Integrity);
        }
        let ordinal = self.acknowledgements.len() + 1;
        if ordinal > self.registration.settings.max_commits
            || temporaries >= MAX_CONTROL_TEMPORARIES
        {
            return Err(DecisionLifecycleLedgerError::Capacity);
        }
        let bytes = serde_json::to_vec(&Acknowledgement {
            schema_version: ACK_SCHEMA.to_owned(),
            ordinal,
            previous_head: self.head,
            head,
        })?;
        write_control(&self.root, &format!("ack-{ordinal:04}.json"), &bytes)?;
        self.head = head;
        self.acknowledgements.push(control_hash(&bytes));
        Ok(())
    }
}

/// Clock-free inspection holds the writer lock. It exposes a verified tail
/// without acknowledging it; callers must retain both anchors outside this root.
pub struct BackendDecisionSnapshot {
    ledger: DecisionLifecycleLedgerSnapshot,
    registration_sha256: ContentHash,
    acknowledged_head: DecisionLifecycleLedgerHead,
    authority_sha256: ContentHash,
    root: PathBuf,
    registration: Registration,
    predecessors: Vec<BackendDecisionSnapshot>,
}
impl BackendDecisionSnapshot {
    #[must_use]
    pub fn has_retained_unacknowledged_tail(&self) -> bool {
        self.predecessors
            .iter()
            .chain(std::iter::once(self))
            .any(Self::has_unacknowledged_tail)
    }

    /// Exact identity binding to complete stopped event history, not source/policy qualification.
    pub fn verify_event_references(
        &self,
        events: &crate::lifecycle::BackendLifecycleSnapshot,
        limits: eew_core::DecisionEventBindingLimits,
    ) -> Result<eew_core::DecisionEventBindingReport, eew_core::DecisionEventBindingError> {
        let previous = self
            .predecessors
            .iter()
            .map(|snapshot| &snapshot.ledger)
            .collect::<Vec<_>>();
        let event_journals = events.retained_event_journals().collect::<Vec<_>>();
        self.ledger
            .verify_event_references(&previous, &event_journals, limits)
    }

    pub fn verify_reference_content(
        &self,
        artifact_root: &Path,
        limits: eew_core::DecisionReferenceContentLimits,
    ) -> Result<eew_core::DecisionReferenceContentReport, eew_core::DecisionReferenceContentError>
    {
        let previous = self
            .predecessors
            .iter()
            .map(|snapshot| &snapshot.ledger)
            .collect::<Vec<_>>();
        self.ledger
            .verify_reference_content_with_predecessors(artifact_root, limits, &previous)
    }

    #[must_use]
    pub fn ledger(&self) -> &DecisionLifecycleLedgerSnapshot {
        &self.ledger
    }
    #[must_use]
    pub const fn registration_sha256(&self) -> ContentHash {
        self.registration_sha256
    }
    #[must_use]
    pub const fn acknowledged_head(&self) -> DecisionLifecycleLedgerHead {
        self.acknowledged_head
    }
    #[must_use]
    pub fn has_unacknowledged_tail(&self) -> bool {
        self.ledger.head() != self.acknowledged_head
    }
}
fn check_acknowledgements(
    ledger: &DecisionLifecycleLedgerSnapshot,
    heads: &[DecisionLifecycleLedgerHead],
) -> Result<(), BackendDecisionError> {
    if !heads.iter().all(|head| ledger.contains_head(*head)) {
        return Err(BackendDecisionError::InvalidControl);
    }
    Ok(())
}

pub struct BackendDecision {
    root: PathBuf,
    clock: Arc<dyn Clock>,
    worker: DecisionLifecycleLedgerWorker,
    settings: BackendDecisionSettings,
    owner: DecisionLifecycleOwner,
    registration_sha256: ContentHash,
    checkpoint_sha256: ContentHash,
    head: DecisionLifecycleLedgerHead,
    ledger_stored_bytes: u64,
    pending: Option<
        oneshot::Receiver<Result<DecisionLifecycleCommitReceipt, DecisionLifecycleLedgerError>>,
    >,
    faulted: bool,
    lease_clock_faulted: bool,
}
impl BackendDecision {
    /// Check the durable control and ledger evidence for a publication from a
    /// fresh, same-process writer. The caller supplies the previously verified
    /// published head when the cut advances beyond the startup recovery.
    pub fn verify_fresh_publication(
        root: &Path,
        view: &DecisionView,
        previous: Option<DecisionLifecycleLedgerHead>,
        revisions: &[DecisionLifecycleRecord],
    ) -> Result<(), BackendDecisionError> {
        let (root, previous_head, continued) =
            Self::verify_publication_acknowledgement(root, view, previous)?;
        DecisionLifecycleLedger::verify_publication_commit(
            &root.join("ledger"),
            previous_head,
            view.acknowledged_head,
            view.checkpoint_sha256,
            revisions,
            continued,
        )?;
        Ok(())
    }

    /// Verify a durable terminal-prune acknowledgement and its exact stamped command.
    pub fn verify_fresh_terminal_prune(
        root: &Path,
        view: &DecisionView,
        previous: DecisionLifecycleLedgerHead,
        expected: DecisionLifecycleRef,
        checked_at: ClockReading,
    ) -> Result<(), BackendDecisionError> {
        let (root, previous_head, continued) =
            Self::verify_publication_acknowledgement(root, view, Some(previous))?;
        DecisionLifecycleLedger::verify_publication_terminal_prune(
            &root.join("ledger"),
            previous_head,
            view.acknowledged_head,
            view.checkpoint_sha256,
            expected,
            checked_at,
            continued,
        )?;
        Ok(())
    }

    fn verify_publication_acknowledgement(
        root: &Path,
        view: &DecisionView,
        previous: Option<DecisionLifecycleLedgerHead>,
    ) -> Result<(PathBuf, DecisionLifecycleLedgerHead, bool), BackendDecisionError> {
        let root = resolve_root(root)?;
        let registration = read_registration(&root)?;
        let registration_bytes =
            serde_json::to_vec(&registration).map_err(DecisionLifecycleLedgerError::from)?;
        let continued = registration.continuation.is_some();
        if (continued && previous.is_none())
            || control_hash(&registration_bytes) != view.registration_sha256
            || registration.authority_sha256 != view.authority_sha256
            || registration.settings != view.current_writer
        {
            return Err(BackendDecisionError::InvalidControl);
        }
        let previous_head = previous.unwrap_or(registration.genesis);
        let head = view.acknowledged_head;
        if previous_head.sequence.checked_add(1) != Some(head.sequence)
            || head.sequence > registration.settings.max_commits as u64
        {
            return Err(BackendDecisionError::InvalidControl);
        }
        // Fresh writers acknowledge the startup recovery at ordinal one.
        // Every later publication advancement must acknowledge exactly one commit.
        let ordinal = usize::try_from(previous_head.sequence)
            .map_err(|_| BackendDecisionError::InvalidControl)?;
        let expected = Acknowledgement {
            schema_version: ACK_SCHEMA.to_owned(),
            ordinal,
            previous_head,
            head,
        };
        let bytes = read_control(&root.join(format!("ack-{ordinal:04}.json")))?;
        if bytes != serde_json::to_vec(&expected).map_err(DecisionLifecycleLedgerError::from)? {
            return Err(BackendDecisionError::InvalidControl);
        }
        Ok((root, previous_head, continued))
    }

    pub fn read_snapshot(
        root: impl Into<PathBuf>,
        registration_sha256: ContentHash,
        acknowledged_head: DecisionLifecycleLedgerHead,
    ) -> Result<BackendDecisionSnapshot, BackendDecisionError> {
        Self::read_snapshot_with_predecessors(root, registration_sha256, acknowledged_head, &[])
    }

    /// Blocking initialization; call on a storage thread before attaching it.
    /// Registration is retained before genesis. An interrupted registered
    /// initialization may finish, but existing commits are never reinitialized.
    pub fn open_or_create(
        root: impl Into<PathBuf>,
        settings: BackendDecisionSettings,
        bootstrap_authority: ContentHash,
        clock_epoch: ContentHash,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, BackendDecisionError> {
        Self::open_or_create_with_predecessors(
            root,
            settings,
            bootstrap_authority,
            clock_epoch,
            clock,
            &[],
        )
    }

    pub fn open_or_create_with_predecessors(
        root: impl Into<PathBuf>,
        settings: BackendDecisionSettings,
        bootstrap_authority: ContentHash,
        clock_epoch: ContentHash,
        clock: Arc<dyn Clock>,
        predecessors: &[PathBuf],
    ) -> Result<Self, BackendDecisionError> {
        let mut root = root.into();
        let bootstrap_config = settings.config(bootstrap_authority)?;
        let registration = if root.exists() {
            root = resolve_root(&root)?;
            let registration = read_registration(&root)?;
            let mut fixed = settings.clone();
            fixed.producer = registration.settings.producer;
            if registration.settings != fixed {
                return Err(BackendDecisionError::InvalidControl);
            }
            registration
        } else {
            if !predecessors.is_empty() {
                return Err(DecisionLifecycleLedgerError::PredecessorRequired.into());
            }
            let registration = Registration {
                schema_version: BACKEND_DECISION_REGISTRATION_SCHEMA.to_owned(),
                authority_sha256: bootstrap_authority,
                genesis_epoch_sha256: clock_epoch,
                settings: settings.clone(),
                genesis: DecisionLifecycleLedger::expected_genesis_head(
                    bootstrap_config,
                    clock_epoch,
                )?,
                continuation: None,
            };
            fs::create_dir(&root)
                .map_err(|source| storage_io("create decision control root", source))?;
            root = resolve_root(&root)?;
            write_control(
                &root,
                "registration.json",
                &serde_json::to_vec(&registration).map_err(DecisionLifecycleLedgerError::from)?,
            )?;
            registration
        };
        let (store, _) = read_anchors(&root, &registration, None)?;
        let (ancestors, snapshot) =
            continuation::load_for_startup(&root, &registration, predecessors)?;
        let prior_bytes = snapshot.stored_bytes();
        let (ledger, recovery) = snapshot
            .with_producer(settings.producer)
            .into_writer(clock_epoch, clock.as_ref())?;
        drop(ancestors);
        Self::start_writer(
            root,
            settings,
            clock,
            store,
            ledger,
            recovery.map_or(prior_bytes, |receipt| receipt.stored_bytes()),
        )
    }

    fn start_writer(
        root: PathBuf,
        settings: BackendDecisionSettings,
        clock: Arc<dyn Clock>,
        mut store: AnchorStore,
        ledger: DecisionLifecycleLedger,
        ledger_stored_bytes: u64,
    ) -> Result<Self, BackendDecisionError> {
        let head = ledger.head().ok_or(BackendDecisionError::InvalidControl)?;
        store.acknowledge(head)?;
        let owner = ledger.owner().clone();
        let checkpoint_sha256 = control_hash(
            &owner
                .checkpoint_bytes()
                .map_err(DecisionLifecycleLedgerError::from)?,
        );
        let registration_sha256 = store.registration_sha256;
        let worker = ledger
            .into_worker_with_acknowledger(1, move |receipt| store.acknowledge(receipt.head))?;
        Ok(Self {
            root,
            clock,
            worker,
            settings,
            owner,
            registration_sha256,
            checkpoint_sha256,
            head,
            ledger_stored_bytes,
            pending: None,
            faulted: false,
            lease_clock_faulted: false,
        })
    }

    #[must_use]
    pub fn settings(&self) -> &BackendDecisionSettings {
        &self.settings
    }
    #[must_use]
    pub const fn registration_sha256(&self) -> ContentHash {
        self.registration_sha256
    }
    #[must_use]
    pub const fn checkpoint_sha256(&self) -> ContentHash {
        self.checkpoint_sha256
    }
    #[must_use]
    pub const fn head(&self) -> DecisionLifecycleLedgerHead {
        self.head
    }
    #[must_use]
    pub const fn ledger_stored_bytes(&self) -> u64 {
        self.ledger_stored_bytes
    }
    #[must_use]
    pub fn owner(&self) -> &DecisionLifecycleOwner {
        &self.owner
    }
    #[must_use]
    pub fn records(&self) -> impl ExactSizeIterator<Item = &DecisionLifecycleRecord> {
        self.owner.records()
    }
    #[must_use]
    pub const fn faulted(&self) -> bool {
        self.faulted
    }
    #[must_use]
    pub const fn lease_clock_faulted(&self) -> bool {
        self.lease_clock_faulted
    }

    pub fn submit(
        &mut self,
        command: DecisionLifecycleCommand,
    ) -> Result<(), BackendDecisionError> {
        if self.faulted {
            return Err(BackendDecisionError::NeedsRecovery);
        }
        if self.pending.is_some() {
            return Err(BackendDecisionError::Busy);
        }
        self.pending = Some(
            self.worker
                .client
                .try_submit(command, self.clock.as_ref())?,
        );
        Ok(())
    }
    /// Prepare a lease against the exact submission stamp after evidence storage.
    pub fn submit_measured(
        &mut self,
        prepare: impl FnOnce(eew_core::ClockReading) -> Option<DecisionLifecycleCommand>,
    ) -> Result<bool, BackendDecisionError> {
        if self.faulted {
            return Err(BackendDecisionError::NeedsRecovery);
        }
        if self.pending.is_some() {
            return Err(BackendDecisionError::Busy);
        }
        let at = self
            .clock
            .now()
            .map_err(eew_core::DecisionLifecycleError::from)
            .map_err(DecisionLifecycleLedgerError::from)?;
        if self
            .owner
            .last_processed_monotonic()
            .is_some_and(|last| at.monotonic < last)
        {
            return Err(DecisionLifecycleLedgerError::from(
                eew_core::DecisionLifecycleError::ClockMovedBackwards,
            )
            .into());
        }
        let Some(command) = prepare(at) else {
            return Ok(false);
        };
        self.pending = Some(self.worker.client.try_submit_at(command, at)?);
        Ok(true)
    }
    /// Nonblocking whole-cache adoption after commit and acknowledgement.
    pub fn poll(&mut self) -> Result<Option<DecisionLifecycleCommitReceipt>, BackendDecisionError> {
        let Some(pending) = &mut self.pending else {
            return Ok(None);
        };
        let result = match pending.try_recv() {
            Ok(result) => result,
            Err(oneshot::error::TryRecvError::Empty) => return Ok(None),
            Err(oneshot::error::TryRecvError::Closed) => {
                self.faulted = true;
                self.pending = None;
                return Err(BackendDecisionError::Closed);
            }
        };
        self.pending.take();
        let receipt = match result {
            Ok(receipt) => receipt,
            Err(error) => {
                self.faulted = !matches!(error, DecisionLifecycleLedgerError::Lifecycle(_));
                return Err(error.into());
            }
        };
        let owner = receipt.checkpoint();
        if owner.authority_sha256() != self.owner.authority_sha256()
            || owner.evidence_class() != self.settings.evidence_class
            || receipt.head.sequence <= self.head.sequence
            || control_hash(
                &owner
                    .checkpoint_bytes()
                    .map_err(DecisionLifecycleLedgerError::from)?,
            ) != receipt.checkpoint_sha256
        {
            self.faulted = true;
            return Err(BackendDecisionError::InvalidControl);
        }
        self.owner = owner.clone();
        self.ledger_stored_bytes = receipt.stored_bytes();
        self.checkpoint_sha256 = receipt.checkpoint_sha256;
        self.head = receipt.head;
        self.lease_clock_faulted = false;
        Ok(Some(receipt))
    }
    /// No idle commits. Clock errors/backwards readings remain explicit, and
    /// expiry changes are adopted only after the same two storage barriers.
    pub fn submit_expiry_if_due(&mut self) -> Result<(), BackendDecisionError> {
        if self.faulted || self.pending.is_some() {
            return Ok(());
        }
        let Some(deadline) = self
            .owner
            .records()
            .filter(|record| !record.state.is_terminal())
            .map(|record| record.expires_at_monotonic)
            .min()
        else {
            return Ok(());
        };
        let now = match self.clock.now() {
            Ok(now)
                if self
                    .owner
                    .last_processed_monotonic()
                    .is_none_or(|last| now.monotonic >= last) =>
            {
                now
            }
            _ => {
                self.lease_clock_faulted = true;
                return Ok(());
            }
        };
        self.lease_clock_faulted = false;
        if now.monotonic >= deadline {
            self.submit(DecisionLifecycleCommand::ExpireDue)?;
        }
        Ok(())
    }
    /// Drain accepted work and release the ledger lock on a blocking worker.
    pub fn close_blocking(self) -> Result<(), BackendDecisionError> {
        drop(self.worker.client);
        self.worker
            .completion
            .blocking_recv()
            .map_err(|_| BackendDecisionError::Closed)
    }
    /// Dropping clients drains accepted work; this await acknowledges lock release.
    pub async fn close(self) -> Result<(), BackendDecisionError> {
        drop(self.worker.client);
        self.worker
            .completion
            .await
            .map_err(|_| BackendDecisionError::Closed)
    }
}
