//! Complete acknowledged decision state, without client recovery or policy inference.

use super::{
    BackendDecision, BackendDecisionError, BackendDecisionSettings, DecisionLifecycleLedgerError,
    DecisionLifecycleLedgerHead, control_hash,
};
use eew_core::{DecisionLifecycleOwner, MAX_DECISION_LIFECYCLE_CHECKPOINT_BYTES};
use eew_domain::{ContentHash, EvidenceClass};
use eew_protocol::{BackendMode, Lifecycle, LineageKind, OpaqueId, ProductEnvelope, Sha256Hex};
use serde::{Deserialize, Serialize};

pub const DECISION_VIEW_SCHEMA: &str = "eew.backend-decision.view/1";
pub const REGIONAL_CLOCK_RECOVERY_REASON: &str = "clock_epoch_changed";
pub const REGIONAL_CLOCK_RECOVERY_LINEAGE: &str = "verified-clock-recovery";
pub const REGIONAL_SUCCESSOR_LINEAGE: &str = "regional-policy-successor";

/// Identifies the regional relay's terminal clock-recovery artifact.
#[must_use]
pub fn is_regional_clock_recovery(envelope: &ProductEnvelope) -> bool {
    envelope.lifecycle == Lifecycle::Final
        && envelope.status_reason.as_deref() == Some(REGIONAL_CLOCK_RECOVERY_REASON)
        && envelope.lineage.iter().any(|input| {
            input.kind == LineageKind::Diagnostic
                && input.id.as_str() == REGIONAL_CLOCK_RECOVERY_LINEAGE
                && input.sha256.is_some()
        })
}
/// Read the new scoped declaration linked by a signed terminal recovery envelope.
pub fn regional_successor_declaration(
    envelope: &ProductEnvelope,
) -> Result<Option<Sha256Hex>, &'static str> {
    let mut links = envelope
        .lineage
        .iter()
        .filter(|reference| reference.id.as_str() == REGIONAL_SUCCESSOR_LINEAGE);
    let Some(link) = links.next() else {
        return Ok(None);
    };
    if !is_regional_clock_recovery(envelope)
        || link.kind != LineageKind::Configuration
        || links.next().is_some()
    {
        return Err("invalid regional decision successor link");
    }
    link.sha256
        .map(Some)
        .ok_or("regional decision successor declaration digest missing")
}

/// A regional relay epoch is this prefix followed by the declaration SHA-256.
pub const REGIONAL_DECISION_EPOCH_PREFIX: &str = "regional-policy.";
/// Publication interval for an idle signed regional decision relay.
pub const REGIONAL_DECISION_HEARTBEAT_INTERVAL: std::time::Duration =
    std::time::Duration::from_secs(2);

/// Reads the declaration pin carried by a regional shadow relay's stream epoch.
///
/// # Errors
/// Returns an error if a regional relay epoch contains an invalid SHA-256.
pub fn regional_decision_declaration(
    mode: BackendMode,
    epoch: &OpaqueId,
) -> Result<Option<Sha256Hex>, &'static str> {
    if mode != BackendMode::LiveShadow {
        return Ok(None);
    }
    epoch
        .as_str()
        .strip_prefix(REGIONAL_DECISION_EPOCH_PREFIX)
        .map(Sha256Hex::parse)
        .transpose()
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionViewScope {
    Admitted,
    ModeMismatch,
    PublicationBound,
}
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionViewData {
    pub checkpoint: String,
}
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionView {
    pub schema_version: String,
    pub mode: BackendMode,
    pub scope: DecisionViewScope,
    pub authority_sha256: ContentHash,
    pub registration_sha256: ContentHash,
    pub acknowledged_head: DecisionLifecycleLedgerHead,
    pub checkpoint_sha256: ContentHash,
    pub current_writer: BackendDecisionSettings,
    pub storage_faulted: bool,
    pub lease_clock_faulted: bool,
    pub data: Option<DecisionViewData>,
    pub host_utc_qualified: bool,
    pub data_age_nanos: Option<u64>,
    pub current_leases_evaluated: bool,
    pub policy_references_verified: bool,
    pub scientific_policy_available: bool,
    pub warning_capability: bool,
    pub protective_action_capability: bool,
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
        ) | (BackendMode::LiveShadow, EvidenceClass::ComponentOnly)
    )
}
impl DecisionView {
    /// Validate canonical recorded state. No reference custody, policy validity,
    /// current clock or warning capability is established by this reader.
    pub fn recorded_owner(&self) -> Result<Option<DecisionLifecycleOwner>, BackendDecisionError> {
        let config = self.current_writer.config(self.authority_sha256)?;
        // A v1 reader could previously record this combination as a refusal.
        // Its lack of a checkpoint must remain readable after adding support.
        let legacy_live_refusal = self.mode == BackendMode::LiveShadow
            && self.current_writer.evidence_class == EvidenceClass::ComponentOnly
            && self.scope == DecisionViewScope::ModeMismatch;
        let expected =
            if admitted(self.mode, self.current_writer.evidence_class) && !legacy_live_refusal {
                DecisionViewScope::Admitted
            } else {
                DecisionViewScope::ModeMismatch
            };
        if self.schema_version != DECISION_VIEW_SCHEMA
            || (self.scope != expected
                && !(expected == DecisionViewScope::Admitted
                    && self.scope == DecisionViewScope::PublicationBound))
            || self.host_utc_qualified
            || self.data_age_nanos.is_some()
            || self.current_leases_evaluated
            || self.policy_references_verified
            || self.scientific_policy_available
            || self.warning_capability
            || self.protective_action_capability
            || self.data.is_some() != (self.scope == DecisionViewScope::Admitted)
            || self.acknowledged_head.sequence == 0
            || self.acknowledged_head.sequence > self.current_writer.max_commits as u64
        {
            return Err(BackendDecisionError::InvalidControl);
        }
        let Some(data) = &self.data else {
            return Ok(None);
        };
        if data.checkpoint.len() > MAX_DECISION_LIFECYCLE_CHECKPOINT_BYTES
            || control_hash(data.checkpoint.as_bytes()) != self.checkpoint_sha256
        {
            return Err(BackendDecisionError::InvalidControl);
        }
        let owner = DecisionLifecycleOwner::read_recorded_checkpoint(
            data.checkpoint.as_bytes(),
            config.lifecycle_limits,
        )
        .map_err(DecisionLifecycleLedgerError::from)?;
        if owner.authority_sha256() != self.authority_sha256
            || owner.evidence_class() != self.current_writer.evidence_class
            || owner
                .checkpoint_bytes()
                .map_err(DecisionLifecycleLedgerError::from)?
                != data.checkpoint.as_bytes()
        {
            return Err(BackendDecisionError::InvalidControl);
        }
        Ok(Some(owner))
    }
}
impl BackendDecision {
    pub fn view(&self, mode: BackendMode) -> Result<DecisionView, BackendDecisionError> {
        let scope = if admitted(mode, self.settings.evidence_class) {
            DecisionViewScope::Admitted
        } else {
            DecisionViewScope::ModeMismatch
        };
        let data = if scope == DecisionViewScope::Admitted {
            Some(DecisionViewData {
                checkpoint: String::from_utf8(
                    self.owner
                        .checkpoint_bytes()
                        .map_err(DecisionLifecycleLedgerError::from)?,
                )
                .map_err(|_| BackendDecisionError::InvalidControl)?,
            })
        } else {
            None
        };
        Ok(DecisionView {
            schema_version: DECISION_VIEW_SCHEMA.to_owned(),
            mode,
            scope,
            authority_sha256: self.owner.authority_sha256(),
            registration_sha256: self.registration_sha256,
            acknowledged_head: self.head,
            checkpoint_sha256: self.checkpoint_sha256,
            current_writer: self.settings.clone(),
            storage_faulted: self.faulted,
            lease_clock_faulted: self.lease_clock_faulted,
            data,
            host_utc_qualified: false,
            data_age_nanos: None,
            current_leases_evaluated: false,
            policy_references_verified: false,
            scientific_policy_available: false,
            warning_capability: false,
            protective_action_capability: false,
        })
    }
}
