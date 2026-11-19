//! Recover the last published decision state without admitting an unexposed suffix.

use super::{
    BackendDecision, BackendDecisionError, BackendDecisionSnapshot, DecisionLifecycleLedger,
    DecisionView, control_hash, read_control, read_registration, resolve_root, storage_io,
    write_control,
};
use eew_core::DecisionLifecycleOwner;
use eew_domain::EvidenceClass;
use eew_protocol::BackendMode;
use std::{fs, path::Path};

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
        let root = resolve_root(root)?;
        let registration = read_registration(&root)?;
        if registration.continuation.is_some()
            || view.current_writer != registration.settings
            || !(2..=registration.settings.max_commits as u64)
                .contains(&view.acknowledged_head.sequence)
        {
            return Err(BackendDecisionError::InvalidControl);
        }
        let bytes = read_control(&root.join("registration.json"))?;
        if control_hash(&bytes) != view.registration_sha256 {
            return Err(BackendDecisionError::InvalidControl);
        }
        let destination = resolve_root(destination)?;
        if destination.starts_with(&root)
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
        DecisionLifecycleLedger::stage_published_prefix(
            &root.join("ledger"),
            &ledger,
            view.acknowledged_head,
            limits,
        )?;
        write_control(&destination, "registration.json", &bytes)?;
        // An original observed-policy writer produces one acknowledgement
        // for each advancing commit after the genesis anchor.
        for ordinal in 1..view.acknowledged_head.sequence {
            let name = format!("ack-{ordinal:04}.json");
            write_control(&destination, &name, &read_control(&root.join(&name))?)?;
        }
        let staged = Self::read_snapshot(
            &destination,
            view.registration_sha256,
            view.acknowledged_head,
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
        let ancestor_paths = [staged.to_owned()];
        let current = Self::read_snapshot_with_predecessors(
            successor,
            recovered.registration_sha256,
            recovered.acknowledged_head,
            &ancestor_paths,
        )?;
        let old = current
            .predecessors
            .first()
            .ok_or(BackendDecisionError::InvalidControl)?;
        matches(prior, old)?;
        matches(recovered, &current)?;
        let owner = current.ledger().owner();
        let previous = old.ledger().owner();
        if current.ledger().generation() != 1
            || recovered.acknowledged_head.sequence != 2
            || owner.recorded_clock_epoch_sha256() == previous.recorded_clock_epoch_sha256()
            || owner.records().any(|record| !record.state.is_terminal())
        {
            return Err(BackendDecisionError::InvalidControl);
        }
        Ok(())
    }
}
