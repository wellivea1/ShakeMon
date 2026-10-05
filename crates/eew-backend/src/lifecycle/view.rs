//! Complete acknowledged state, with no client clock recovery or source inference.

use super::{
    BackendLifecycle, BackendLifecycleError, BackendLifecycleSettings, EventLifecycleLedgerError,
    EventLifecycleLedgerHead, control_hash,
};
use eew_core::{EventLifecycleCommand, EventLifecycleOwner, MAX_EVENT_LIFECYCLE_JOURNALS};
use eew_domain::{ContentHash, EvidenceClass};
use eew_protocol::BackendMode;
use serde::{Deserialize, Serialize};

pub const LIFECYCLE_VIEW_SCHEMA: &str = "eew.backend-lifecycle.view/1";

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LifecycleViewScope {
    Admitted,
    ModeMismatch,
    PublicationBound,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LifecycleViewData {
    /// The exact released checkpoint encoding, including allocation and clocks.
    pub checkpoint: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LifecycleView {
    pub schema_version: String,
    pub mode: BackendMode,
    pub scope: LifecycleViewScope,
    pub authority_sha256: ContentHash,
    pub registration_sha256: ContentHash,
    pub journal_generation: u8,
    pub acknowledged_head: EventLifecycleLedgerHead,
    pub checkpoint_sha256: ContentHash,
    /// Current writer configuration, not a claim about all historical producers.
    pub current_writer: BackendLifecycleSettings,
    pub storage_faulted: bool,
    pub lease_clock_faulted: bool,
    pub data: Option<LifecycleViewData>,
    pub host_utc_qualified: bool,
    pub data_age_nanos: Option<u64>,
    pub current_leases_evaluated: bool,
    pub scientific_source_available: bool,
    pub warning_capability: bool,
}

fn admitted(mode: BackendMode, class: EvidenceClass) -> bool {
    matches!(
        (mode, class),
        (
            BackendMode::OfflineDemo,
            EvidenceClass::SyntheticFaultInjection
        ) | (
            BackendMode::ArchiveReplay,
            EvidenceClass::HistoricalScientificReplay
        )
    )
}

impl LifecycleView {
    /// Validate complete recorded state. Custody/signatures and present lease
    /// validity are not established by this local client-side reader.
    pub fn recorded_owner(&self) -> Result<Option<EventLifecycleOwner>, BackendLifecycleError> {
        let config = self.current_writer.config(self.authority_sha256)?;
        let expected_scope = if admitted(self.mode, self.current_writer.evidence_class) {
            LifecycleViewScope::Admitted
        } else {
            LifecycleViewScope::ModeMismatch
        };
        if self.schema_version != LIFECYCLE_VIEW_SCHEMA
            || (self.scope != expected_scope
                && !(expected_scope == LifecycleViewScope::Admitted
                    && self.scope == LifecycleViewScope::PublicationBound))
            || self.journal_generation >= MAX_EVENT_LIFECYCLE_JOURNALS
            || self.host_utc_qualified
            || self.data_age_nanos.is_some()
            || self.current_leases_evaluated
            || self.scientific_source_available
            || self.warning_capability
            || self.data.is_some() != (self.scope == LifecycleViewScope::Admitted)
        {
            return Err(BackendLifecycleError::InvalidControl);
        }
        if self.acknowledged_head.sequence == 0
            || self.acknowledged_head.sequence > self.current_writer.max_commits as u64
        {
            return Err(BackendLifecycleError::InvalidControl);
        }
        let Some(data) = &self.data else {
            return Ok(None);
        };
        if control_hash(data.checkpoint.as_bytes()) != self.checkpoint_sha256 {
            return Err(BackendLifecycleError::InvalidControl);
        }
        let owner = EventLifecycleOwner::read_recorded_checkpoint(
            data.checkpoint.as_bytes(),
            config.lifecycle_limits,
        )
        .map_err(EventLifecycleLedgerError::from)?;
        if owner.authority_sha256() != self.authority_sha256
            || owner.evidence_class() != self.current_writer.evidence_class
            || owner
                .checkpoint_bytes()
                .map_err(EventLifecycleLedgerError::from)?
                != data.checkpoint.as_bytes()
        {
            return Err(BackendLifecycleError::InvalidControl);
        }
        Ok(Some(owner))
    }
}

impl BackendLifecycle {
    pub fn view(&self, mode: BackendMode) -> Result<LifecycleView, BackendLifecycleError> {
        let scope = if admitted(mode, self.evidence_class()) {
            LifecycleViewScope::Admitted
        } else {
            LifecycleViewScope::ModeMismatch
        };
        let data = if scope == LifecycleViewScope::Admitted {
            Some(LifecycleViewData {
                checkpoint: String::from_utf8(
                    self.owner
                        .checkpoint_bytes()
                        .map_err(EventLifecycleLedgerError::from)?,
                )
                .map_err(|_| BackendLifecycleError::InvalidControl)?,
            })
        } else {
            None
        };
        Ok(LifecycleView {
            schema_version: LIFECYCLE_VIEW_SCHEMA.to_owned(),
            mode,
            scope,
            authority_sha256: self.owner.authority_sha256(),
            registration_sha256: self.registration_sha256,
            journal_generation: self.generation,
            acknowledged_head: self.head,
            checkpoint_sha256: self.checkpoint_sha256,
            current_writer: self.settings.clone(),
            storage_faulted: self.faulted,
            lease_clock_faulted: self.lease_clock_faulted,
            data,
            host_utc_qualified: false,
            data_age_nanos: None,
            current_leases_evaluated: false,
            scientific_source_available: false,
            warning_capability: false,
        })
    }

    /// Submit one expiry batch only when a retained nonterminal deadline is due.
    pub fn submit_expiry_if_due(&mut self) -> Result<(), BackendLifecycleError> {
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
            self.submit(EventLifecycleCommand::ExpireDue)?;
        }
        Ok(())
    }
}
