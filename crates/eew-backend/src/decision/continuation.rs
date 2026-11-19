//! Registered handoff and bounded retained-predecessor verification.

use super::{
    AnchorStore, BACKEND_DECISION_CONTINUATION_SCHEMA, BackendDecision, BackendDecisionError,
    BackendDecisionSnapshot, ContentHash, DecisionLifecycleLedger, DecisionLifecycleLedgerError,
    DecisionLifecycleLedgerHead, DecisionLifecycleLedgerSnapshot, DecisionLifecycleProducer,
    DecisionView, Deserialize, Registration, Serialize, check_acknowledgements, control_hash,
    read_anchors, read_control, read_registration, resolve_root, storage_io, write_control,
};
use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Predecessor {
    pub generation: u8,
    pub(super) registration_sha256: ContentHash,
    pub(super) head: DecisionLifecycleLedgerHead,
    checkpoint_sha256: ContentHash,
}

fn identity(registration: &Registration) -> Result<ContentHash, BackendDecisionError> {
    Ok(control_hash(
        &serde_json::to_vec(registration).map_err(DecisionLifecycleLedgerError::from)?,
    ))
}

fn check_predecessor(
    registration: &Registration,
    parent: &BackendDecisionSnapshot,
) -> Result<(), BackendDecisionError> {
    let previous = registration
        .continuation
        .as_ref()
        .ok_or(BackendDecisionError::InvalidControl)?;
    let mut inherited = parent.registration.settings.clone();
    inherited.producer = registration.settings.producer;
    let expected = parent
        .ledger
        .plan_continuation(registration.settings.producer)?;
    if previous.generation != parent.ledger.generation() + 1
        || previous.registration_sha256 != parent.registration_sha256
        || previous.head != parent.ledger.head()
        || previous.checkpoint_sha256
            != control_hash(
                &parent
                    .ledger
                    .owner()
                    .checkpoint_bytes()
                    .map_err(DecisionLifecycleLedgerError::from)?,
            )
        || registration.authority_sha256 != parent.authority_sha256
        || registration.settings != inherited
        || registration.genesis_epoch_sha256 != parent.ledger.owner().recorded_clock_epoch_sha256()
        || registration.genesis != expected.head()
    {
        return Err(BackendDecisionError::InvalidControl);
    }
    Ok(())
}

fn wrap(
    root: &Path,
    registration: &Registration,
    store: &AnchorStore,
    ledger: DecisionLifecycleLedgerSnapshot,
) -> BackendDecisionSnapshot {
    BackendDecisionSnapshot {
        ledger,
        registration_sha256: store.registration_sha256,
        authority_sha256: registration.authority_sha256,
        acknowledged_head: store.head,
        root: root.to_owned(),
        registration: registration.clone(),
        predecessors: Vec::new(),
    }
}

fn read_level(
    root: &Path,
    registration: &Registration,
    registration_sha256: ContentHash,
    required_head: Option<DecisionLifecycleLedgerHead>,
    parent: Option<&BackendDecisionSnapshot>,
) -> Result<BackendDecisionSnapshot, BackendDecisionError> {
    let (store, heads) = read_anchors(root, registration, required_head)?;
    if store.registration_sha256 != registration_sha256 {
        return Err(BackendDecisionError::InvalidControl);
    }
    let config = registration
        .settings
        .config(registration.authority_sha256)?;
    let ledger = if registration.continuation.is_some() {
        let parent = parent.ok_or(DecisionLifecycleLedgerError::PredecessorRequired)?;
        check_predecessor(registration, parent)?;
        DecisionLifecycleLedger::read_continued_snapshot(
            root.join("ledger"),
            config,
            store.head,
            &parent.ledger,
            registration_sha256,
        )?
    } else {
        if parent.is_some() {
            return Err(BackendDecisionError::InvalidControl);
        }
        DecisionLifecycleLedger::read_snapshot(root.join("ledger"), config, store.head)?
    };
    check_acknowledgements(&ledger, &heads)?;
    let (checked, checked_heads) = read_anchors(root, registration, required_head)?;
    if control_hash(&read_control(&root.join("registration.json"))?) != registration_sha256
        || checked.head != store.head
        || checked.acknowledgements != store.acknowledgements
        || checked_heads != heads
    {
        return Err(BackendDecisionError::InvalidControl);
    }
    store.check_retained()?;
    Ok(wrap(root, registration, &store, ledger))
}

fn ancestors(
    paths: &[PathBuf],
    registration: &Registration,
) -> Result<Vec<BackendDecisionSnapshot>, BackendDecisionError> {
    let generation = registration
        .continuation
        .as_ref()
        .map_or(0, |previous| previous.generation);
    if paths.len() != usize::from(generation)
        || paths.len() >= usize::from(eew_core::MAX_DECISION_LIFECYCLE_JOURNALS)
    {
        return Err(DecisionLifecycleLedgerError::PredecessorRequired.into());
    }
    let descriptions = paths
        .iter()
        .map(|path| {
            let root = resolve_root(path)?;
            let description = read_registration(&root)?;
            Ok((root, description))
        })
        .collect::<Result<Vec<_>, BackendDecisionError>>()?;
    let mut snapshots = Vec::with_capacity(paths.len());
    for (index, (root, description)) in descriptions.iter().enumerate() {
        let next = descriptions
            .get(index + 1)
            .map_or(registration, |(_, next)| next);
        let required = next
            .continuation
            .as_ref()
            .ok_or(BackendDecisionError::InvalidControl)?;
        let snapshot = read_level(
            root,
            description,
            required.registration_sha256,
            None,
            snapshots.last(),
        )?;
        if snapshot.ledger.head() != required.head
            || control_hash(
                &snapshot
                    .ledger
                    .owner()
                    .checkpoint_bytes()
                    .map_err(DecisionLifecycleLedgerError::from)?,
            ) != required.checkpoint_sha256
        {
            return Err(BackendDecisionError::InvalidControl);
        }
        snapshots.push(snapshot);
    }
    Ok(snapshots)
}

pub(super) fn load_for_startup(
    root: &Path,
    registration: &Registration,
    paths: &[PathBuf],
) -> Result<
    (
        Vec<BackendDecisionSnapshot>,
        DecisionLifecycleLedgerSnapshot,
    ),
    BackendDecisionError,
> {
    let mut previous = ancestors(paths, registration)?;
    let binding = identity(registration)?;
    if !root
        .join("ledger/commit-00000000000000000001.json")
        .exists()
    {
        let (store, _) = read_anchors(root, registration, None)?;
        if store.head != registration.genesis {
            return Err(BackendDecisionError::InvalidControl);
        }
        if registration.continuation.is_some() {
            let parent = previous
                .last_mut()
                .ok_or(DecisionLifecycleLedgerError::PredecessorRequired)?;
            check_predecessor(registration, parent)?;
            let plan = parent
                .ledger
                .plan_continuation(registration.settings.producer)?;
            parent.ledger.seal_continuation(&plan, binding)?;
            let snapshot = DecisionLifecycleLedger::finish_registered_continuation(
                root.join("ledger"),
                &parent.ledger,
                &plan,
                binding,
            )?;
            return Ok((previous, snapshot));
        }
        let ledger = DecisionLifecycleLedger::finish_registered_creation(
            root.join("ledger"),
            registration
                .settings
                .config(registration.authority_sha256)?,
            registration.genesis_epoch_sha256,
            registration.genesis,
        )?;
        drop(ledger);
    }
    let snapshot = read_level(root, registration, binding, None, previous.last())?;
    Ok((previous, snapshot.ledger))
}

impl BackendDecision {
    /// Bind the same-clock continuation to the already verified predecessor view.
    pub fn verify_live_publication_continuation(
        predecessor_root: &Path,
        predecessor: &DecisionView,
        successor_root: &Path,
        successor: &DecisionView,
    ) -> Result<(), BackendDecisionError> {
        let old = resolve_root(predecessor_root)?;
        let new = resolve_root(successor_root)?;
        let previous = read_registration(&old)?;
        let registration = read_registration(&new)?;
        let generation = previous
            .continuation
            .as_ref()
            .map_or(1, |old| old.generation + 1);
        let owner = predecessor
            .recorded_owner()?
            .ok_or(BackendDecisionError::InvalidControl)?;
        let link = Predecessor {
            generation,
            registration_sha256: predecessor.registration_sha256,
            head: predecessor.acknowledged_head,
            checkpoint_sha256: predecessor.checkpoint_sha256,
        };
        if identity(&previous)? != predecessor.registration_sha256
            || identity(&registration)? != successor.registration_sha256
            || registration.continuation.as_ref() != Some(&link)
            || registration.genesis != successor.acknowledged_head
            || registration.genesis_epoch_sha256 != owner.recorded_clock_epoch_sha256()
            || predecessor.authority_sha256 != successor.authority_sha256
            || registration.authority_sha256 != predecessor.authority_sha256
            || previous.settings != predecessor.current_writer
            || registration.settings != predecessor.current_writer
            || registration.settings != successor.current_writer
            || successor.checkpoint_sha256 != predecessor.checkpoint_sha256
        {
            return Err(BackendDecisionError::InvalidControl);
        }
        DecisionLifecycleLedger::verify_live_publication_continuation(
            &old.join("ledger"),
            predecessor.acknowledged_head,
            &owner,
            &new.join("ledger"),
            successor.acknowledged_head,
            successor.registration_sha256,
            registration
                .settings
                .config(registration.authority_sha256)?,
        )?;
        Ok(())
    }

    /// Seal the active, fully acknowledged ledger and transfer the same live
    /// checkpoint and clock to a registered successor on a blocking worker.
    pub fn continue_live(
        self,
        destination: impl Into<PathBuf>,
        predecessors: &[PathBuf],
    ) -> Result<Self, BackendDecisionError> {
        if self.pending.is_some() {
            return Err(BackendDecisionError::Busy);
        }
        if self.faulted || self.lease_clock_faulted {
            return Err(BackendDecisionError::NeedsRecovery);
        }
        let root = self.root.clone();
        let clock = self.clock.clone();
        let settings = self.settings.clone();
        let registration_sha256 = self.registration_sha256;
        let head = self.head;
        let owner = self.owner.clone();
        self.close_blocking()?;

        let parent =
            Self::read_snapshot_with_predecessors(root, registration_sha256, head, predecessors)?;
        if parent.ledger.head() != head
            || parent.acknowledged_head != head
            || parent.ledger.owner() != &owner
        {
            return Err(BackendDecisionError::InvalidControl);
        }
        let successor =
            Self::continue_snapshot(parent, predecessors, destination.into(), settings.producer)?;
        if successor.acknowledged_head != successor.registration.genesis
            || successor.ledger.head() != successor.registration.genesis
        {
            return Err(BackendDecisionError::InvalidControl);
        }
        let (store, _) = read_anchors(&successor.root, &successor.registration, None)?;
        let bytes = successor.ledger.stored_bytes();
        let ledger = successor.ledger.into_live_continuation_writer()?;
        drop(successor.predecessors);
        Self::start_writer(successor.root, settings, clock, store, ledger, bytes)
    }

    /// Oldest-to-newest predecessor locations are runtime inputs, never written
    /// into immutable identities. Every retained root and seal is replay-verified.
    pub fn read_snapshot_with_predecessors(
        root: impl Into<PathBuf>,
        registration_sha256: ContentHash,
        acknowledged_head: DecisionLifecycleLedgerHead,
        predecessors: &[PathBuf],
    ) -> Result<BackendDecisionSnapshot, BackendDecisionError> {
        let root = resolve_root(&root.into())?;
        let registration = read_registration(&root)?;
        let previous = ancestors(predecessors, &registration)?;
        let mut snapshot = read_level(
            &root,
            &registration,
            registration_sha256,
            Some(acknowledged_head),
            previous.last(),
        )?;
        snapshot.predecessors = previous;
        Ok(snapshot)
    }

    /// Explicitly register and finish a stopped root's handoff. No clock is read;
    /// returned leases are recorded state until writer startup applies recovery.
    pub fn continue_registered(
        root: impl Into<PathBuf>,
        registration_sha256: ContentHash,
        acknowledged_head: DecisionLifecycleLedgerHead,
        predecessors: &[PathBuf],
        destination: impl Into<PathBuf>,
        producer: DecisionLifecycleProducer,
    ) -> Result<BackendDecisionSnapshot, BackendDecisionError> {
        let parent = Self::read_snapshot_with_predecessors(
            root,
            registration_sha256,
            acknowledged_head,
            predecessors,
        )?;
        Self::continue_snapshot(parent, predecessors, destination.into(), producer)
    }

    fn continue_snapshot(
        mut parent: BackendDecisionSnapshot,
        predecessors: &[PathBuf],
        destination: PathBuf,
        producer: DecisionLifecycleProducer,
    ) -> Result<BackendDecisionSnapshot, BackendDecisionError> {
        let plan = parent.ledger.plan_continuation(producer)?;
        let mut settings = parent.registration.settings.clone();
        settings.producer = producer;
        let registration = Registration {
            schema_version: BACKEND_DECISION_CONTINUATION_SCHEMA.to_owned(),
            authority_sha256: parent.authority_sha256,
            genesis_epoch_sha256: parent.ledger.owner().recorded_clock_epoch_sha256(),
            settings,
            genesis: plan.head(),
            continuation: Some(Predecessor {
                generation: parent.ledger.generation() + 1,
                registration_sha256: parent.registration_sha256,
                head: parent.ledger.head(),
                checkpoint_sha256: control_hash(
                    &parent
                        .ledger
                        .owner()
                        .checkpoint_bytes()
                        .map_err(DecisionLifecycleLedgerError::from)?,
                ),
            }),
        };
        let binding = identity(&registration)?;
        let container = destination
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let container = resolve_root(container)?;
        let destination = container.join(
            destination
                .file_name()
                .ok_or(BackendDecisionError::InvalidControl)?,
        );
        for old in std::iter::once(&parent.root).chain(predecessors) {
            let old = resolve_root(old)?;
            if destination.starts_with(&old) || old.starts_with(&destination) {
                return Err(BackendDecisionError::InvalidControl);
            }
        }
        let destination_exists = destination.exists();
        let sealed_to = parent.ledger.successor_registration_sha256();
        // Registration precedes sealing. A sealed source may resume its exact
        // existing destination, but must never create a second writer namespace.
        if sealed_to.is_some_and(|expected| expected != binding)
            || (sealed_to.is_some() && !destination_exists)
        {
            return Err(BackendDecisionError::InvalidControl);
        }
        if destination_exists {
            let _regular = resolve_root(&destination)?;
            if read_control(&destination.join("registration.json"))?
                != serde_json::to_vec(&registration).map_err(DecisionLifecycleLedgerError::from)?
            {
                return Err(BackendDecisionError::InvalidControl);
            }
        } else {
            fs::create_dir(&destination)
                .map_err(|source| storage_io("create continuation registration root", source))?;
            write_control(
                &destination,
                "registration.json",
                &serde_json::to_vec(&registration).map_err(DecisionLifecycleLedgerError::from)?,
            )?;
        }
        let destination = resolve_root(&destination)?;
        parent.ledger.seal_continuation(&plan, binding)?;
        if !destination
            .join("ledger/commit-00000000000000000001.json")
            .exists()
        {
            let ledger = DecisionLifecycleLedger::finish_registered_continuation(
                destination.join("ledger"),
                &parent.ledger,
                &plan,
                binding,
            )?;
            let (store, heads) = read_anchors(&destination, &registration, None)?;
            check_acknowledgements(&ledger, &heads)?;
            let snapshot = wrap(&destination, &registration, &store, ledger);
            return Ok(retain_parent(snapshot, parent));
        }
        let snapshot = read_level(&destination, &registration, binding, None, Some(&parent))?;
        Ok(retain_parent(snapshot, parent))
    }
}

fn retain_parent(
    mut snapshot: BackendDecisionSnapshot,
    mut parent: BackendDecisionSnapshot,
) -> BackendDecisionSnapshot {
    snapshot.predecessors = std::mem::take(&mut parent.predecessors);
    snapshot.predecessors.push(parent);
    snapshot
}
