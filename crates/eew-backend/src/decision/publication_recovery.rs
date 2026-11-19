//! Recover the last published decision state without admitting an unexposed suffix.

use super::{
    BackendDecision, BackendDecisionError, BackendDecisionSnapshot, DecisionLifecycleLedger,
    DecisionLifecycleLedgerHead, DecisionView, Registration, control_hash, read_control,
    read_registration, resolve_root, storage_io, write_control,
};
use eew_core::DecisionLifecycleOwner;
use eew_domain::{ContentHash, EvidenceClass};
use eew_protocol::BackendMode;
use std::{
    fs,
    path::{Path, PathBuf},
};

fn matches(
    view: &DecisionView,
    snapshot: &BackendDecisionSnapshot,
) -> Result<(), BackendDecisionError> {
    let owner = view
        .recorded_owner()?
        .ok_or(BackendDecisionError::InvalidControl)?;
    if view.mode != BackendMode::LiveShadow
        || view.current_writer.evidence_class != EvidenceClass::ComponentOnly
        || view.storage_faulted
        || view.lease_clock_faulted
        || view.current_writer != snapshot.registration.settings
        || view.registration_sha256 != snapshot.registration_sha256()
        || view.acknowledged_head != snapshot.acknowledged_head()
        || view.acknowledged_head != snapshot.ledger().head()
        || checkpoint(&owner)? != checkpoint(snapshot.ledger().owner())?
    {
        return Err(BackendDecisionError::InvalidControl);
    }
    Ok(())
}

fn checkpoint(
    owner: &DecisionLifecycleOwner,
) -> Result<eew_domain::ContentHash, BackendDecisionError> {
    Ok(control_hash(
        &owner
            .checkpoint_bytes()
            .map_err(eew_core::DecisionLifecycleLedgerError::from)?,
    ))
}

impl BackendDecision {
    /// Stage and replay the exact registered prefix that an independent
    /// publication verified. The original control and ledger files stay intact.
    /// The caller must use the copy only to retire this published state.
    pub fn stage_published_prefix(
        root: &Path,
        destination: &Path,
        view: &DecisionView,
    ) -> Result<(), BackendDecisionError> {
        Self::stage_published_prefix_with_predecessors(root, destination, view, &[], &[])
    }

    pub fn stage_published_prefix_with_predecessors(
        root: &Path,
        destination: &Path,
        view: &DecisionView,
        predecessors: &[PathBuf],
        staged_predecessors: &[PathBuf],
    ) -> Result<(), BackendDecisionError> {
        let root = resolve_root(root)?;
        let registration = read_registration(&root)?;
        let generation = registration
            .continuation
            .as_ref()
            .map_or(0, |prior| prior.generation);
        let minimum_head = if generation == 0 { 2 } else { 1 };
        if usize::from(generation) != predecessors.len()
            || predecessors.len() != staged_predecessors.len()
            || view.current_writer != registration.settings
            || !(minimum_head..=registration.settings.max_commits as u64)
                .contains(&view.acknowledged_head.sequence)
        {
            return Err(BackendDecisionError::InvalidControl);
        }
        let bytes = read_control(&root.join("registration.json"))?;
        if control_hash(&bytes) != view.registration_sha256 {
            return Err(BackendDecisionError::InvalidControl);
        }
        let mut successor = registration.clone();
        let mut successor_sha256 = view.registration_sha256;
        for (origin, staged) in predecessors.iter().zip(staged_predecessors).rev() {
            let origin = resolve_root(origin)?;
            let previous = successor
                .continuation
                .as_ref()
                .ok_or(BackendDecisionError::InvalidControl)?;
            let recorded = read_registration(&origin)?;
            let recorded_bytes = read_control(&origin.join("registration.json"))?;
            if control_hash(&recorded_bytes) != previous.registration_sha256 {
                return Err(BackendDecisionError::InvalidControl);
            }
            stage_segment(
                &origin,
                staged,
                &recorded,
                &recorded_bytes,
                previous.head,
                Some(successor_sha256),
            )?;
            successor_sha256 = previous.registration_sha256;
            successor = recorded;
        }
        stage_segment(
            &root,
            destination,
            &registration,
            &bytes,
            view.acknowledged_head,
            None,
        )?;
        let staged = Self::read_snapshot_with_predecessors(
            destination,
            view.registration_sha256,
            view.acknowledged_head,
            staged_predecessors,
        )?;
        matches(view, &staged)
    }

    /// Reverify the staged published state and its first durable clock
    /// recovery. This reader accepts a terminal successor with one recovery
    /// commit following its registered continuation genesis.
    pub fn verify_published_recovery(
        staged: &Path,
        prior: &DecisionView,
        successor: &Path,
        recovered: &DecisionView,
    ) -> Result<(), BackendDecisionError> {
        Self::verify_published_recovery_with_predecessors(staged, prior, successor, recovered, &[])
    }

    pub fn verify_published_recovery_with_predecessors(
        staged: &Path,
        prior: &DecisionView,
        successor: &Path,
        recovered: &DecisionView,
        predecessors: &[PathBuf],
    ) -> Result<(), BackendDecisionError> {
        let mut ancestor_paths = predecessors.to_vec();
        ancestor_paths.push(staged.to_owned());
        let current = Self::read_snapshot_with_predecessors(
            successor,
            recovered.registration_sha256,
            recovered.acknowledged_head,
            &ancestor_paths,
        )?;
        let old = current
            .predecessors
            .last()
            .ok_or(BackendDecisionError::InvalidControl)?;
        matches(prior, old)?;
        matches(recovered, &current)?;
        let owner = current.ledger().owner();
        let previous = old.ledger().owner();
        if usize::from(current.ledger().generation()) != ancestor_paths.len()
            || recovered.acknowledged_head.sequence != 2
            || owner.recorded_clock_epoch_sha256() == previous.recorded_clock_epoch_sha256()
            || owner.records().any(|record| !record.state.is_terminal())
        {
            return Err(BackendDecisionError::InvalidControl);
        }
        Ok(())
    }
}

fn stage_segment(
    root: &Path,
    destination: &Path,
    registration: &Registration,
    bytes: &[u8],
    head: DecisionLifecycleLedgerHead,
    successor: Option<ContentHash>,
) -> Result<(), BackendDecisionError> {
    let destination = resolve_root(destination)?;
    if destination.starts_with(root)
        || root.starts_with(&destination)
        || fs::read_dir(&destination)
            .map_err(|source| storage_io("read staged decision directory", source))?
            .next()
            .is_some()
    {
        return Err(BackendDecisionError::InvalidControl);
    }
    let ledger = destination.join("ledger");
    fs::create_dir(&ledger)
        .map_err(|source| storage_io("create staged decision ledger", source))?;
    let limits = registration
        .settings
        .config(registration.authority_sha256)?
        .storage_limits;
    if let Some(successor) = successor {
        DecisionLifecycleLedger::stage_sealed_publication(
            &root.join("ledger"),
            &ledger,
            head,
            limits,
            successor,
        )?;
    } else {
        DecisionLifecycleLedger::stage_published_prefix(
            &root.join("ledger"),
            &ledger,
            head,
            limits,
        )?;
    }
    write_control(&destination, "registration.json", bytes)?;
    for ordinal in 1..head.sequence {
        let name = format!("ack-{ordinal:04}.json");
        write_control(&destination, &name, &read_control(&root.join(&name))?)?;
    }
    Ok(())
}
