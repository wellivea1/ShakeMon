//! Registered handoff and bounded retained-predecessor verification.

use super::{
    AnchorStore, BACKEND_LIFECYCLE_CONTINUATION_SCHEMA, BackendLifecycle, BackendLifecycleError,
    BackendLifecycleSnapshot, ContentHash, Deserialize, EventLifecycleLedger,
    EventLifecycleLedgerError, EventLifecycleLedgerHead, EventLifecycleLedgerSnapshot,
    EventLifecycleProducer, Registration, Serialize, check_acknowledgements, control_hash,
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
    registration_sha256: ContentHash,
    head: EventLifecycleLedgerHead,
    checkpoint_sha256: ContentHash,
}

fn identity(registration: &Registration) -> Result<ContentHash, BackendLifecycleError> {
    Ok(control_hash(
        &serde_json::to_vec(registration).map_err(EventLifecycleLedgerError::from)?,
    ))
}

fn check_predecessor(
    registration: &Registration,
    parent: &BackendLifecycleSnapshot,
) -> Result<(), BackendLifecycleError> {
    let previous = registration
        .continuation
        .as_ref()
        .ok_or(BackendLifecycleError::InvalidControl)?;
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
                    .map_err(EventLifecycleLedgerError::from)?,
            )
        || registration.authority_sha256 != parent.authority_sha256
        || registration.settings != inherited
        || registration.genesis_epoch_sha256 != parent.ledger.owner().recorded_clock_epoch_sha256()
        || registration.genesis != expected.head()
    {
        return Err(BackendLifecycleError::InvalidControl);
    }
    Ok(())
}

fn wrap(
    root: &Path,
    registration: &Registration,
    store: &AnchorStore,
    ledger: EventLifecycleLedgerSnapshot,
) -> BackendLifecycleSnapshot {
    BackendLifecycleSnapshot {
        ledger,
        registration_sha256: store.registration_sha256,
        authority_sha256: registration.authority_sha256,
        evidence_class: registration.settings.evidence_class,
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
    required_head: Option<EventLifecycleLedgerHead>,
    parent: Option<&BackendLifecycleSnapshot>,
) -> Result<BackendLifecycleSnapshot, BackendLifecycleError> {
    let (store, heads) = read_anchors(root, registration, required_head)?;
    if store.registration_sha256 != registration_sha256 {
        return Err(BackendLifecycleError::InvalidControl);
    }
    let config = registration
        .settings
        .config(registration.authority_sha256)?;
    let ledger = if registration.continuation.is_some() {
        let parent = parent.ok_or(EventLifecycleLedgerError::PredecessorRequired)?;
        check_predecessor(registration, parent)?;
        EventLifecycleLedger::read_continued_snapshot(
            root.join("ledger"),
            config,
            store.head,
            &parent.ledger,
            registration_sha256,
        )?
    } else {
        if parent.is_some() {
            return Err(BackendLifecycleError::InvalidControl);
        }
        EventLifecycleLedger::read_snapshot(root.join("ledger"), config, store.head)?
    };
    check_acknowledgements(&ledger, &heads)?;
    let (checked, checked_heads) = read_anchors(root, registration, required_head)?;
    if control_hash(&read_control(&root.join("registration.json"))?) != registration_sha256
        || checked.ordinal != store.ordinal
        || checked.head != store.head
        || checked.last_ack_sha256 != store.last_ack_sha256
        || checked_heads != heads
    {
        return Err(BackendLifecycleError::InvalidControl);
    }
    Ok(wrap(root, registration, &store, ledger))
}

fn ancestors(
    paths: &[PathBuf],
    registration: &Registration,
) -> Result<Vec<BackendLifecycleSnapshot>, BackendLifecycleError> {
    let generation = registration
        .continuation
        .as_ref()
        .map_or(0, |previous| previous.generation);
    if paths.len() != usize::from(generation)
        || paths.len() >= usize::from(eew_core::MAX_EVENT_LIFECYCLE_JOURNALS)
    {
        return Err(EventLifecycleLedgerError::PredecessorRequired.into());
    }
    let descriptions = paths
        .iter()
        .map(|path| {
            let root = resolve_root(path)?;
            let description = read_registration(&root)?;
            Ok((root, description))
        })
        .collect::<Result<Vec<_>, BackendLifecycleError>>()?;
    let mut snapshots = Vec::with_capacity(paths.len());
    for (index, (root, description)) in descriptions.iter().enumerate() {
        let next = descriptions
            .get(index + 1)
            .map_or(registration, |(_, next)| next);
        let required = next
            .continuation
            .as_ref()
            .ok_or(BackendLifecycleError::InvalidControl)?;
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
                    .map_err(EventLifecycleLedgerError::from)?,
            ) != required.checkpoint_sha256
        {
            return Err(BackendLifecycleError::InvalidControl);
        }
        snapshots.push(snapshot);
    }
    Ok(snapshots)
}

pub(super) fn load_for_startup(
    root: &Path,
    registration: &Registration,
    paths: &[PathBuf],
) -> Result<(Vec<BackendLifecycleSnapshot>, EventLifecycleLedgerSnapshot), BackendLifecycleError> {
    let mut previous = ancestors(paths, registration)?;
    let binding = identity(registration)?;
    if !root
        .join("ledger/commit-00000000000000000001.json")
        .exists()
    {
        let (store, _) = read_anchors(root, registration, None)?;
        if store.head != registration.genesis {
            return Err(BackendLifecycleError::InvalidControl);
        }
        if registration.continuation.is_some() {
            let parent = previous
                .last_mut()
                .ok_or(EventLifecycleLedgerError::PredecessorRequired)?;
            check_predecessor(registration, parent)?;
            let plan = parent
                .ledger
                .plan_continuation(registration.settings.producer)?;
            parent.ledger.seal_continuation(&plan, binding)?;
            let snapshot = EventLifecycleLedger::finish_registered_continuation(
                root.join("ledger"),
                &parent.ledger,
                &plan,
                binding,
            )?;
            return Ok((previous, snapshot));
        }
        let ledger = EventLifecycleLedger::finish_registered_creation(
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

impl BackendLifecycle {
    /// Oldest-to-newest predecessor locations are runtime inputs, never written
    /// into immutable identities. Every retained root and seal is replay-verified.
    pub fn read_snapshot_with_predecessors(
        root: impl Into<PathBuf>,
        registration_sha256: ContentHash,
        acknowledged_head: EventLifecycleLedgerHead,
        predecessors: &[PathBuf],
    ) -> Result<BackendLifecycleSnapshot, BackendLifecycleError> {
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
        acknowledged_head: EventLifecycleLedgerHead,
        predecessors: &[PathBuf],
        destination: impl Into<PathBuf>,
        producer: EventLifecycleProducer,
    ) -> Result<BackendLifecycleSnapshot, BackendLifecycleError> {
        let mut parent = Self::read_snapshot_with_predecessors(
            root,
            registration_sha256,
            acknowledged_head,
            predecessors,
        )?;
        let plan = parent.ledger.plan_continuation(producer)?;
        let mut settings = parent.registration.settings.clone();
        settings.producer = producer;
        let registration = Registration {
            schema_version: BACKEND_LIFECYCLE_CONTINUATION_SCHEMA.to_owned(),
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
                        .map_err(EventLifecycleLedgerError::from)?,
                ),
            }),
        };
        let binding = identity(&registration)?;
        let destination = destination.into();
        let container = destination
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let container = resolve_root(container)?;
        let destination = container.join(
            destination
                .file_name()
                .ok_or(BackendLifecycleError::InvalidControl)?,
        );
        for old in std::iter::once(&parent.root).chain(predecessors) {
            let old = resolve_root(old)?;
            if destination.starts_with(&old) || old.starts_with(&destination) {
                return Err(BackendLifecycleError::InvalidControl);
            }
        }
        let destination_exists = destination.exists();
        let sealed_to = parent.ledger.successor_registration_sha256();
        // Registration precedes sealing. A sealed source may resume its exact
        // existing destination, but must never create a second writer namespace.
        if sealed_to.is_some_and(|expected| expected != binding)
            || (sealed_to.is_some() && !destination_exists)
        {
            return Err(BackendLifecycleError::InvalidControl);
        }
        if destination_exists {
            let _regular = resolve_root(&destination)?;
            if read_control(&destination.join("registration.json"))?
                != serde_json::to_vec(&registration).map_err(EventLifecycleLedgerError::from)?
            {
                return Err(BackendLifecycleError::InvalidControl);
            }
        } else {
            fs::create_dir(&destination)
                .map_err(|source| storage_io("create continuation registration root", source))?;
            write_control(
                &destination,
                "registration.json",
                &serde_json::to_vec(&registration).map_err(EventLifecycleLedgerError::from)?,
            )?;
        }
        let destination = resolve_root(&destination)?;
        parent.ledger.seal_continuation(&plan, binding)?;
        if !destination
            .join("ledger/commit-00000000000000000001.json")
            .exists()
        {
            let ledger = EventLifecycleLedger::finish_registered_continuation(
                destination.join("ledger"),
                &parent.ledger,
                &plan,
                binding,
            )?;
            let (store, heads) = read_anchors(&destination, &registration, None)?;
            check_acknowledgements(&ledger, &heads)?;
            return Ok(retain_parent(
                wrap(&destination, &registration, &store, ledger),
                parent,
            ));
        }
        let snapshot = read_level(&destination, &registration, binding, None, Some(&parent))?;
        Ok(retain_parent(snapshot, parent))
    }
}

fn retain_parent(
    mut snapshot: BackendLifecycleSnapshot,
    mut parent: BackendLifecycleSnapshot,
) -> BackendLifecycleSnapshot {
    snapshot.predecessors = std::mem::take(&mut parent.predecessors);
    snapshot.predecessors.push(parent);
    snapshot
}
