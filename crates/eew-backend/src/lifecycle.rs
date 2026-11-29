//! Backend-owned lifecycle cache. Commits and acknowledgement anchors precede
//! adoption. Storage runs outside the service state machine; this produces no
//! source solution, geometry, warning or association score.

use eew_capture::ImmutableObjectWriter;
use eew_core::{
    Clock, EventLifecycleCommand, EventLifecycleCommitReceipt, EventLifecycleLedger,
    EventLifecycleLedgerConfig, EventLifecycleLedgerError, EventLifecycleLedgerHead,
    EventLifecycleLedgerLimits, EventLifecycleLedgerSnapshot, EventLifecycleLedgerWorker,
    EventLifecycleLimits, EventLifecycleOwner, EventLifecycleProducer, EventLifecycleRecord,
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
mod view;
pub use view::{LIFECYCLE_VIEW_SCHEMA, LifecycleView, LifecycleViewData, LifecycleViewScope};
#[cfg(test)]
pub(crate) mod tests;

pub const BACKEND_LIFECYCLE_REGISTRATION_SCHEMA: &str = "eew.backend-lifecycle.registration/1";
pub const BACKEND_LIFECYCLE_CONTINUATION_SCHEMA: &str = "eew.backend-lifecycle.registration/2";
const ACK_SCHEMA: &str = "eew.backend-lifecycle.acknowledgement/1";
const MAX_CONTROL_BYTES: u64 = 16_384;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BackendLifecycleSettings {
    pub evidence_class: EvidenceClass,
    pub producer: EventLifecycleProducer,
    pub max_events: usize,
    pub max_evidence_refs: usize,
    pub max_lineage_refs: usize,
    pub max_commits: usize,
    pub max_storage_bytes: u64,
}

impl BackendLifecycleSettings {
    fn config(
        &self,
        authority: ContentHash,
    ) -> Result<EventLifecycleLedgerConfig, EventLifecycleLedgerError> {
        Ok(EventLifecycleLedgerConfig {
            authority_sha256: authority,
            evidence_class: self.evidence_class,
            producer: self.producer,
            lifecycle_limits: EventLifecycleLimits::new(
                self.max_events,
                self.max_evidence_refs,
                self.max_lineage_refs,
            )?,
            storage_limits: EventLifecycleLedgerLimits::new(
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
    settings: BackendLifecycleSettings,
    genesis: EventLifecycleLedgerHead,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    continuation: Option<continuation::Predecessor>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Acknowledgement {
    schema_version: String,
    ordinal: usize,
    previous_head: EventLifecycleLedgerHead,
    head: EventLifecycleLedgerHead,
}

#[derive(Debug, thiserror::Error)]
pub enum BackendLifecycleError {
    #[error("backend lifecycle storage: {0}")]
    Ledger(#[from] EventLifecycleLedgerError),
    #[error("backend lifecycle control record is invalid")]
    InvalidControl,
    #[error("backend lifecycle request is already pending")]
    Busy,
    #[error("backend lifecycle needs verified reopen")]
    NeedsRecovery,
    #[error("backend lifecycle worker stopped before acknowledgement")]
    Closed,
    #[error("backend lifecycle is not configured for the current mode")]
    ModeMismatch,
}

fn storage_io(operation: &'static str, source: std::io::Error) -> EventLifecycleLedgerError {
    EventLifecycleLedgerError::Io { operation, source }
}

fn control_hash(bytes: &[u8]) -> ContentHash {
    ContentHash::from_bytes(Sha256::digest(bytes).into())
}

fn read_control(path: &Path) -> Result<Vec<u8>, BackendLifecycleError> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|source| storage_io("inspect lifecycle control", source))?;
    if !metadata.file_type().is_file() || metadata.len() > MAX_CONTROL_BYTES {
        return Err(BackendLifecycleError::InvalidControl);
    }
    let mut bytes = Vec::new();
    File::open(path)
        .map_err(|source| storage_io("open lifecycle control", source))?
        .take(MAX_CONTROL_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|source| storage_io("read lifecycle control", source))?;
    if bytes.len() as u64 > MAX_CONTROL_BYTES {
        return Err(BackendLifecycleError::InvalidControl);
    }
    Ok(bytes)
}

fn write_control(root: &Path, name: &str, bytes: &[u8]) -> Result<(), EventLifecycleLedgerError> {
    if bytes.len() as u64 > MAX_CONTROL_BYTES {
        return Err(EventLifecycleLedgerError::Capacity);
    }
    let mut writer = ImmutableObjectWriter::create(root, name)?;
    writer.write(bytes)?;
    writer.promote()?;
    Ok(())
}

fn resolve_root(root: &Path) -> Result<PathBuf, BackendLifecycleError> {
    let metadata = fs::symlink_metadata(root)
        .map_err(|source| storage_io("inspect lifecycle root", source))?;
    if !metadata.file_type().is_dir() {
        return Err(BackendLifecycleError::InvalidControl);
    }
    root.canonicalize()
        .map_err(|source| storage_io("resolve lifecycle root", source).into())
}

fn read_registration(root: &Path) -> Result<Registration, BackendLifecycleError> {
    let bytes = read_control(&root.join("registration.json"))?;
    let registration: Registration =
        serde_json::from_slice(&bytes).map_err(|_| BackendLifecycleError::InvalidControl)?;
    if serde_json::to_vec(&registration).map_err(|_| BackendLifecycleError::InvalidControl)?
        != bytes
        || match (
            &registration.continuation,
            registration.schema_version.as_str(),
        ) {
            (None, BACKEND_LIFECYCLE_REGISTRATION_SCHEMA) => {
                registration.genesis
                    != EventLifecycleLedger::expected_genesis_head(
                        registration
                            .settings
                            .config(registration.authority_sha256)?,
                        registration.genesis_epoch_sha256,
                    )?
            }
            (Some(previous), BACKEND_LIFECYCLE_CONTINUATION_SCHEMA) => {
                let _bounded = registration
                    .settings
                    .config(registration.authority_sha256)?;
                registration.genesis.sequence != 1
                    || previous.generation == 0
                    || previous.generation >= eew_core::MAX_EVENT_LIFECYCLE_JOURNALS
            }
            _ => true,
        }
    {
        return Err(BackendLifecycleError::InvalidControl);
    }
    Ok(registration)
}

fn read_anchors(
    root: &Path,
    registration: &Registration,
    required_head: Option<EventLifecycleLedgerHead>,
) -> Result<(AnchorStore, Vec<EventLifecycleLedgerHead>), BackendLifecycleError> {
    let mut ack_files = Vec::new();
    let mut entries = 0;
    for entry in fs::read_dir(root)
        .map_err(|source| storage_io("read lifecycle control inventory", source))?
    {
        entries += 1;
        if entries > registration.settings.max_commits + 18 {
            return Err(BackendLifecycleError::InvalidControl);
        }
        let entry = entry.map_err(|source| storage_io("read lifecycle control entry", source))?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| BackendLifecycleError::InvalidControl)?;
        if name == "registration.json" || name == "ledger" {
            continue;
        }
        if name.starts_with("ack-") && name.ends_with(".json") {
            ack_files.push(name);
        } else if name.starts_with(".eew-object-") && name.ends_with(".tmp") {
            let _retained = read_control(&entry.path())?;
        } else {
            return Err(BackendLifecycleError::InvalidControl);
        }
    }
    ack_files.sort_unstable();
    let mut store = AnchorStore {
        root: root.to_owned(),
        ordinal: 0,
        head: registration.genesis,
        max_commits: registration.settings.max_commits,
        registration_sha256: control_hash(
            &serde_json::to_vec(registration).map_err(EventLifecycleLedgerError::from)?,
        ),
        last_ack_sha256: None,
    };
    let mut anchor_seen = required_head.is_none_or(|head| head == store.head);
    let mut heads = vec![store.head];
    for file_name in ack_files {
        let bytes = read_control(&root.join(&file_name))?;
        let ack: Acknowledgement =
            serde_json::from_slice(&bytes).map_err(|_| BackendLifecycleError::InvalidControl)?;
        if serde_json::to_vec(&ack).map_err(|_| BackendLifecycleError::InvalidControl)? != bytes
            || ack.schema_version != ACK_SCHEMA
            || ack.ordinal != store.ordinal + 1
            || file_name != format!("ack-{:04}.json", ack.ordinal)
            || ack.previous_head != store.head
            || ack.head.sequence <= store.head.sequence
        {
            return Err(BackendLifecycleError::InvalidControl);
        }
        store.ordinal = ack.ordinal;
        store.head = ack.head;
        heads.push(store.head);
        store.last_ack_sha256 = Some(control_hash(&bytes));
        anchor_seen |= required_head == Some(store.head);
    }
    if !anchor_seen {
        return Err(BackendLifecycleError::InvalidControl);
    }
    Ok((store, heads))
}

fn check_acknowledgements(
    snapshot: &EventLifecycleLedgerSnapshot,
    heads: &[EventLifecycleLedgerHead],
) -> Result<(), BackendLifecycleError> {
    if !heads.iter().all(|head| snapshot.contains_head(*head)) {
        return Err(BackendLifecycleError::InvalidControl);
    }
    Ok(())
}

/// Registered, verified recorded state. Keeps the ledger's writer lock held.
/// A tail after the acknowledged head is visible but is not adopted or repaired.
pub struct BackendLifecycleSnapshot {
    ledger: EventLifecycleLedgerSnapshot,
    registration_sha256: ContentHash,
    authority_sha256: ContentHash,
    evidence_class: EvidenceClass,
    acknowledged_head: EventLifecycleLedgerHead,
    root: PathBuf,
    registration: Registration,
    predecessors: Vec<BackendLifecycleSnapshot>,
}

impl BackendLifecycleSnapshot {
    #[must_use]
    pub fn has_retained_unacknowledged_tail(&self) -> bool {
        self.predecessors
            .iter()
            .chain(std::iter::once(self))
            .any(Self::has_unacknowledged_tail)
    }

    pub(crate) fn retained_event_journals(
        &self,
    ) -> impl Iterator<Item = (&EventLifecycleLedgerSnapshot, EventLifecycleLedgerHead)> + '_ {
        self.predecessors
            .iter()
            .chain(std::iter::once(self))
            .map(|snapshot| (&snapshot.ledger, snapshot.acknowledged_head))
    }

    #[must_use]
    pub fn ledger(&self) -> &EventLifecycleLedgerSnapshot {
        &self.ledger
    }

    #[must_use]
    pub const fn registration_sha256(&self) -> ContentHash {
        self.registration_sha256
    }

    #[must_use]
    pub const fn authority_sha256(&self) -> ContentHash {
        self.authority_sha256
    }

    #[must_use]
    pub const fn evidence_class(&self) -> EvidenceClass {
        self.evidence_class
    }

    #[must_use]
    pub const fn acknowledged_head(&self) -> EventLifecycleLedgerHead {
        self.acknowledged_head
    }

    #[must_use]
    pub fn has_unacknowledged_tail(&self) -> bool {
        self.ledger.head() != self.acknowledged_head
    }
}

struct AnchorStore {
    root: PathBuf,
    ordinal: usize,
    head: EventLifecycleLedgerHead,
    max_commits: usize,
    registration_sha256: ContentHash,
    last_ack_sha256: Option<ContentHash>,
}
impl AnchorStore {
    fn acknowledge(
        &mut self,
        head: EventLifecycleLedgerHead,
    ) -> Result<(), EventLifecycleLedgerError> {
        let registration = read_control(&self.root.join("registration.json"))
            .map_err(|_| EventLifecycleLedgerError::Integrity)?;
        if control_hash(&registration) != self.registration_sha256 {
            return Err(EventLifecycleLedgerError::Integrity);
        }
        if let Some(expected) = self.last_ack_sha256 {
            let bytes = read_control(&self.root.join(format!("ack-{:04}.json", self.ordinal)))
                .map_err(|_| EventLifecycleLedgerError::Integrity)?;
            if control_hash(&bytes) != expected {
                return Err(EventLifecycleLedgerError::Integrity);
            }
        }
        if head == self.head {
            return Ok(());
        }
        if head.sequence <= self.head.sequence {
            return Err(EventLifecycleLedgerError::Integrity);
        }
        let ordinal = self
            .ordinal
            .checked_add(1)
            .ok_or(EventLifecycleLedgerError::Capacity)?;
        if ordinal > self.max_commits {
            return Err(EventLifecycleLedgerError::Capacity);
        }
        let record = Acknowledgement {
            schema_version: ACK_SCHEMA.to_owned(),
            ordinal,
            previous_head: self.head,
            head,
        };
        let bytes = serde_json::to_vec(&record)?;
        write_control(&self.root, &format!("ack-{ordinal:04}.json"), &bytes)?;
        self.ordinal = ordinal;
        self.head = head;
        self.last_ack_sha256 = Some(control_hash(&bytes));
        Ok(())
    }
}

struct Pending {
    receiver: oneshot::Receiver<Result<EventLifecycleCommitReceipt, EventLifecycleLedgerError>>,
}

pub struct BackendLifecycle {
    clock: Arc<dyn Clock>,
    worker: EventLifecycleLedgerWorker,
    settings: BackendLifecycleSettings,
    owner: EventLifecycleOwner,
    registration_sha256: ContentHash,
    generation: u8,
    checkpoint_sha256: ContentHash,
    head: EventLifecycleLedgerHead,
    pending: Option<Pending>,
    faulted: bool,
    lease_clock_faulted: bool,
}

impl BackendLifecycle {
    /// Inspect a stopped registered backend, including one whose ledger is full.
    /// Both anchors must be retained outside this root by the caller. Later
    /// acknowledgements/tails are verified, but no clock, cache or files change.
    pub fn read_snapshot(
        root: impl Into<PathBuf>,
        registration_sha256: ContentHash,
        acknowledged_head: EventLifecycleLedgerHead,
    ) -> Result<BackendLifecycleSnapshot, BackendLifecycleError> {
        Self::read_snapshot_with_predecessors(root, registration_sha256, acknowledged_head, &[])
    }

    /// Blocking initialization; call on a storage thread before attaching it.
    /// Registration is retained before genesis. An interrupted registered
    /// initialization may finish, but existing commits are never reinitialized.
    pub fn open_or_create(
        root: impl Into<PathBuf>,
        settings: BackendLifecycleSettings,
        bootstrap_authority: ContentHash,
        clock_epoch: ContentHash,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, BackendLifecycleError> {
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
        settings: BackendLifecycleSettings,
        bootstrap_authority: ContentHash,
        clock_epoch: ContentHash,
        clock: Arc<dyn Clock>,
        predecessors: &[PathBuf],
    ) -> Result<Self, BackendLifecycleError> {
        let mut root = root.into();
        let bootstrap_config = settings.config(bootstrap_authority)?;
        let registration = if root.exists() {
            root = resolve_root(&root)?;
            let registration = read_registration(&root)?;
            let mut fixed = settings.clone();
            fixed.producer = registration.settings.producer;
            if registration.settings != fixed {
                return Err(BackendLifecycleError::InvalidControl);
            }
            registration
        } else {
            if !predecessors.is_empty() {
                return Err(EventLifecycleLedgerError::PredecessorRequired.into());
            }
            let registration = Registration {
                schema_version: BACKEND_LIFECYCLE_REGISTRATION_SCHEMA.to_owned(),
                authority_sha256: bootstrap_authority,
                genesis_epoch_sha256: clock_epoch,
                settings: settings.clone(),
                genesis: EventLifecycleLedger::expected_genesis_head(
                    bootstrap_config,
                    clock_epoch,
                )?,
                continuation: None,
            };
            fs::create_dir(&root)
                .map_err(|source| storage_io("create lifecycle control root", source))?;
            root = resolve_root(&root)?;
            write_control(
                &root,
                "registration.json",
                &serde_json::to_vec(&registration).map_err(EventLifecycleLedgerError::from)?,
            )?;
            registration
        };
        let (mut store, _) = read_anchors(&root, &registration, None)?;
        let (ancestors, snapshot) =
            continuation::load_for_startup(&root, &registration, predecessors)?;
        let generation = snapshot.generation();
        let (ledger, _) = snapshot
            .with_producer(settings.producer)
            .into_writer(clock_epoch, clock.as_ref())?;
        drop(ancestors);
        let head = ledger.head().ok_or(BackendLifecycleError::InvalidControl)?;
        store.acknowledge(head)?;
        let owner = ledger.owner().clone();
        let checkpoint_sha256 = control_hash(
            &owner
                .checkpoint_bytes()
                .map_err(EventLifecycleLedgerError::from)?,
        );
        let registration_sha256 = store.registration_sha256;
        let worker = ledger
            .into_worker_with_acknowledger(1, move |receipt| store.acknowledge(receipt.head))?;
        Ok(Self {
            clock,
            worker,
            settings,
            owner,
            registration_sha256,
            generation,
            checkpoint_sha256,
            head,
            pending: None,
            faulted: false,
            lease_clock_faulted: false,
        })
    }

    #[must_use]
    pub fn evidence_class(&self) -> EvidenceClass {
        self.settings.evidence_class
    }
    #[must_use]
    pub fn head(&self) -> EventLifecycleLedgerHead {
        self.head
    }
    #[must_use]
    pub(crate) fn registration_sha256(&self) -> ContentHash {
        self.registration_sha256
    }
    pub(crate) fn owner(&self) -> &EventLifecycleOwner {
        &self.owner
    }
    #[must_use]
    pub fn records(&self) -> impl ExactSizeIterator<Item = &EventLifecycleRecord> {
        self.owner.records()
    }
    #[must_use]
    pub fn faulted(&self) -> bool {
        self.faulted
    }

    #[must_use]
    pub const fn lease_clock_faulted(&self) -> bool {
        self.lease_clock_faulted
    }

    pub fn submit(&mut self, command: EventLifecycleCommand) -> Result<(), BackendLifecycleError> {
        self.queue(command, None)
    }

    /// The source owner supplies the clock attached to its original command.
    pub(crate) fn submit_with_clock(
        &mut self,
        command: EventLifecycleCommand,
        clock: &dyn Clock,
    ) -> Result<(), BackendLifecycleError> {
        self.queue(command, Some(clock))
    }

    fn queue(
        &mut self,
        command: EventLifecycleCommand,
        clock: Option<&dyn Clock>,
    ) -> Result<(), BackendLifecycleError> {
        if self.faulted {
            return Err(BackendLifecycleError::NeedsRecovery);
        }
        if self.pending.is_some() {
            return Err(BackendLifecycleError::Busy);
        }
        let receiver = self
            .worker
            .client
            .try_submit(command, clock.unwrap_or(self.clock.as_ref()))?;
        self.pending = Some(Pending { receiver });
        Ok(())
    }

    /// Nonblocking adoption. No cache changes occur before both storage barriers.
    pub fn poll(&mut self) -> Result<Option<EventLifecycleCommitReceipt>, BackendLifecycleError> {
        let Some(pending) = &mut self.pending else {
            return Ok(None);
        };
        let result = match pending.receiver.try_recv() {
            Ok(result) => result,
            Err(oneshot::error::TryRecvError::Empty) => return Ok(None),
            Err(oneshot::error::TryRecvError::Closed) => {
                self.faulted = true;
                self.pending = None;
                return Err(BackendLifecycleError::Closed);
            }
        };
        self.pending
            .take()
            .ok_or(BackendLifecycleError::InvalidControl)?;
        let receipt = match result {
            Ok(receipt) => receipt,
            Err(error) => {
                self.faulted = !matches!(error, EventLifecycleLedgerError::Lifecycle(_));
                return Err(error.into());
            }
        };
        let owner = receipt.checkpoint();
        if owner.authority_sha256() != self.owner.authority_sha256()
            || owner.evidence_class() != self.settings.evidence_class
            || control_hash(
                &owner
                    .checkpoint_bytes()
                    .map_err(EventLifecycleLedgerError::from)?,
            ) != receipt.checkpoint_sha256
        {
            self.faulted = true;
            return Err(BackendLifecycleError::InvalidControl);
        }
        self.owner = owner.clone();
        self.lease_clock_faulted = false;
        self.checkpoint_sha256 = receipt.checkpoint_sha256;
        self.head = receipt.head;
        Ok(Some(receipt))
    }

    /// Drains storage independently of client/UI lifetimes; never deletes history.
    pub async fn close(self) -> Result<(), BackendLifecycleError> {
        drop(self.worker.client);
        self.worker
            .completion
            .await
            .map_err(|_| BackendLifecycleError::Closed)
    }
}
