//! Volatile historical replay preview, using the existing decision state machine.
//! This owner has replay clocks and cannot adopt the host-clock delivery ledger.
use super::{
    EvaluationContext, PREVIEW_SCHEMA, PolicyConfig, PolicyProfile, PolicyRule, PolicyScore,
    QUALIFICATION, evaluate_track,
};
use crate::{BackendError, identity};
use eew_core::{
    ClockReading, DecisionAction, DecisionBasis, DecisionDraft, DecisionLifecycleCommand,
    DecisionLifecycleLimits, DecisionLifecycleOwner, DecisionLifecycleRecord, DecisionLifecycleRef,
    DecisionTargetRef,
};
use eew_domain::{
    ContentHash, DurationNanos, EvidenceClass, MonotonicTimestamp, ServerReceiptTimestamp,
};
use eew_products::{
    direct_motion::{self, DirectMotionNowcast, MotionMeasure},
    geometry::GeoPoint,
    site_motion::{NominalSiteMotion, PointResult},
    source_prediction::{Measure, SourcePredictionField},
};
use eew_protocol::{
    Lifecycle, MonitoredSite, ProducerIdentity, ProductEnvelope, ProductKind, ProductStore,
    ProtocolTimestamp, Revision, Sha256Hex,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

mod evaluations;
#[cfg(test)]
mod tests;
pub use evaluations::{EVALUATIONS_QUALIFICATION, EVALUATIONS_SCHEMA, EvaluationHistory};

const ORIGINAL_RECEIPT_QUALIFICATION: &str = "experimental historical observed-motion policy preview using verified receipt UTC and monotonic pairs; host and sample UTC accuracy unqualified; thresholds use observed finite-window motion; no current decision, warning or protective-action capability";
const MAX_EPISODES: usize = 128;
const MAX_HISTORY: usize = 512;
type EpisodeKey = (String, String, u64, String);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreviewScope {
    Evaluated,
    CapacityExceeded,
    MessageBudgetExceeded,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyEvaluation {
    pub site_id: String,
    pub site_revision: u64,
    pub policy_id: String,
    pub policy_sha256: ContentHash,
    pub parent_product_id: String,
    pub parent_revision: u64,
    pub parent_schema: String,
    pub parent_payload_sha256: String,
    pub reference_product_id: String,
    pub reference_revision: u64,
    pub reference_payload_sha256: String,
    pub evaluated_replay_nanos: u64,
    pub evaluated_unix_nanos: i64,
    pub score: PolicyScore,
}
impl PolicyEvaluation {
    pub fn content_hash(&self) -> Result<ContentHash, BackendError> {
        hash(self)
    }
    fn validate(&self, profile: &PolicyProfile) -> Result<(), BackendError> {
        if self.site_id.is_empty()
            || self.site_id.len() > 160
            || self.site_revision == 0
            || self.parent_product_id.is_empty()
            || self.parent_product_id.len() > 160
            || self.parent_revision == 0
            || self.reference_product_id.is_empty()
            || self.reference_product_id.len() > 160
            || self.reference_revision == 0
            || self.policy_sha256 != hash(profile)?
            || self.score.total_uncertainty_known
            || self.score.physically_unwarnable.is_some()
            || self.score.value.is_some_and(|v| !v.is_finite() || v < 0.0)
            || self.score.unavailable.is_some() && self.score.value.is_some()
        {
            return Err(error("invalid recorded policy evaluation"));
        }
        ContentHash::from_hex(&self.parent_payload_sha256).map_err(error)?;
        ContentHash::from_hex(&self.reference_payload_sha256).map_err(error)?;
        match &profile.rule {
            PolicyRule::ObservedFiniteWindow => {
                if !observed_schema(&self.parent_schema)
                    || self.score.units != profile.measure.units()
                    || self.score.source_model_median_si.is_some()
                    || self.score.source_model_aleatory_sigma_ln.is_some()
                    || self.score.nominal_s_lead_s.is_some()
                {
                    return Err(error("observed preview basis mismatch"));
                }
            }
            PolicyRule::ConditionalSource {
                exceedance_threshold_si,
                minimum_nominal_lead_s,
                ..
            } => {
                if self.parent_schema != eew_products::source_prediction::FIELD_SCHEMA
                    || self.score.units != "conditional model aleatory probability"
                    || self.score.value.is_some_and(|v| v > 1.0)
                    || self.score.nominal_s_lead_s.is_some_and(|v| !v.is_finite())
                {
                    return Err(error("conditional source preview basis mismatch"));
                }
                if let Some(p) = self.score.value {
                    let (Some(median), Some(sigma), Some(lead)) = (
                        self.score.source_model_median_si,
                        self.score.source_model_aleatory_sigma_ln,
                        self.score.nominal_s_lead_s,
                    ) else {
                        return Err(error("conditional model parameters missing"));
                    };
                    let expected = eew_source::site_policy::conditional_lognormal_exceedance(
                        median,
                        sigma,
                        *exceedance_threshold_si,
                    )
                    .map_err(error)?;
                    if lead < *minimum_nominal_lead_s
                        || (p - expected).abs()
                            > 16.0 * f64::EPSILON * expected.abs().max(f64::MIN_POSITIVE)
                    {
                        return Err(error("conditional model probability/lead mismatch"));
                    }
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreviewRow {
    pub evaluation: PolicyEvaluation,
    pub evaluation_sha256: ContentHash,
    pub desired_level: Option<u16>,
    pub decision: Option<DecisionLifecycleRef>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyPreview {
    pub schema_version: String,
    pub product_id: String,
    pub revision: u64,
    pub evaluated_replay_nanos: u64,
    pub evaluated_unix_nanos: i64,
    pub configuration_sha256: String,
    pub config: PolicyConfig,
    pub scope: PreviewScope,
    pub evidence_class: EvidenceClass,
    pub rows: Vec<PreviewRow>,
    /// Existing /1 checkpoint reader remains authoritative for recorded state.
    pub checkpoint: Option<String>,
    pub history: Vec<DecisionLifecycleRecord>,
    pub dropped_history_records: u64,
    pub experimental: bool,
    pub warning_capability: bool,
    pub protective_action_capability: bool,
    pub qualification: String,
}

impl PolicyPreview {
    /// Whether this preview uses independently sampled, unqualified receipt clocks.
    #[must_use]
    pub fn uses_original_receipt_clocks(&self) -> bool {
        self.qualification == ORIGINAL_RECEIPT_QUALIFICATION
    }

    /// Validates recorded replay state without adopting it into a host-clock
    /// decision owner, evaluating current leases or authoring a new decision.
    pub fn recorded_owner(&self) -> Result<Option<DecisionLifecycleOwner>, BackendError> {
        self.config.validate().map_err(error)?;
        let supported_evidence = match self.evidence_class {
            EvidenceClass::HistoricalScientificReplay | EvidenceClass::SyntheticFaultInjection => {
                true
            }
            EvidenceClass::ComponentOnly => super::recorded::observed_only(&self.config),
            _ => false,
        };
        let original_receipts = self.uses_original_receipt_clocks();
        let supported_clock_basis = self.qualification == QUALIFICATION
            || (original_receipts
                && matches!(
                    self.evidence_class,
                    EvidenceClass::ComponentOnly | EvidenceClass::SyntheticFaultInjection
                )
                && super::recorded::observed_only(&self.config));
        if !supported_evidence
            || !supported_clock_basis
            || self.schema_version != PREVIEW_SCHEMA
            || self.product_id.is_empty()
            || self.product_id.len() > 160
            || self.revision == 0
            || self.configuration_sha256 != configuration_hash(&self.config)?
            || self.rows.len() > MAX_EPISODES
            || self.history.len() > MAX_HISTORY
            || !self.experimental
            || self.warning_capability
            || self.protective_action_capability
        {
            return Err(error("invalid policy preview header/qualification"));
        }
        if self.scope != PreviewScope::Evaluated {
            if !self.rows.is_empty() || !self.history.is_empty() || self.checkpoint.is_some() {
                return Err(error("refusal cannot carry decisions or values"));
            }
            return Ok(None);
        }
        let bytes = self
            .checkpoint
            .as_ref()
            .ok_or_else(|| error("recorded preview checkpoint missing"))?
            .as_bytes();
        let owner =
            DecisionLifecycleOwner::read_recorded_checkpoint(bytes, limits()?).map_err(error)?;
        if owner.evidence_class() != self.evidence_class
            || owner.last_processed_monotonic()
                != Some(MonotonicTimestamp::from_nanos(self.evaluated_replay_nanos))
            || format!("site-policy-preview/{}", owner.authority_sha256().to_hex())
                != self.product_id
            || owner.checkpoint_bytes().map_err(error)? != bytes
        {
            return Err(error("preview clock/authority/checkpoint mismatch"));
        }
        let mut keys = BTreeSet::new();
        for row in &self.rows {
            let e = &row.evaluation;
            let profile = self
                .config
                .profiles
                .iter()
                .find(|p| p.policy_id == e.policy_id)
                .ok_or_else(|| error("unknown preview policy"))?;
            if e.site_id.is_empty()
                || e.site_id.len() > 160
                || e.site_revision == 0
                || e.parent_product_id.is_empty()
                || e.parent_product_id.len() > 160
                || e.parent_revision == 0
                || e.reference_product_id.is_empty()
                || e.reference_product_id.len() > 160
                || e.reference_revision == 0
                || e.evaluated_replay_nanos != self.evaluated_replay_nanos
                || e.evaluated_unix_nanos != self.evaluated_unix_nanos
                || e.policy_sha256 != hash(profile)?
                || row.evaluation_sha256 != hash(e)?
                || e.score.total_uncertainty_known
                || e.score.physically_unwarnable.is_some()
                || e.score.value.is_some_and(|v| !v.is_finite() || v < 0.0)
                || e.score.unavailable.is_some() && e.score.value.is_some()
                || !keys.insert((
                    &e.site_id,
                    e.site_revision,
                    &e.policy_id,
                    &e.parent_product_id,
                ))
            {
                return Err(error("invalid policy evaluation identity or uncertainty"));
            }
            e.validate(profile)?;
            if let Some(identity) = row.decision {
                let record = owner
                    .record(identity.decision_id)
                    .ok_or_else(|| error("preview decision missing"))?;
                if record.identity != identity
                    || record.basis.policy_sha256 != e.policy_sha256
                    || record.basis.policy_class != profile.policy_class
                    || !record.state.is_terminal()
                        && (record.basis.evaluation_sha256 != row.evaluation_sha256
                            || row.desired_level != Some(record.level))
                {
                    return Err(error("preview decision binding mismatch"));
                }
            }
        }
        let mut refs = BTreeSet::new();
        let mut last = 0;
        let mut last_utc = None;
        for record in &self.history {
            let utc = record.generated_at_utc.utc().unix_nanos();
            owner.validate_recorded_revision(record).map_err(error)?;
            if record.schema_version != eew_core::DECISION_LIFECYCLE_RECORD_SCHEMA
                || record.identity.decision_id.authority_sha256 != owner.authority_sha256()
                || record.clock_epoch_sha256 != owner.recorded_clock_epoch_sha256()
                || record.evidence_class != self.evidence_class
                || record.generated_at_monotonic.nanos() < last
                || record.generated_at_monotonic.nanos() > self.evaluated_replay_nanos
                || utc > self.evaluated_unix_nanos
                || original_receipts && last_utc.is_some_and(|last| utc < last)
                || !refs.insert((
                    record.identity.decision_id.sequence,
                    record.identity.revision,
                ))
            {
                return Err(error("invalid recorded preview history"));
            }
            last = record.generated_at_monotonic.nanos();
            last_utc = Some(utc);
        }
        Ok(Some(owner))
    }
}

#[derive(Clone)]
struct Episode {
    decision: DecisionLifecycleRef,
    signal: ContentHash,
    evaluation: PolicyEvaluation,
}
#[derive(Clone)]
pub(crate) struct Runtime {
    config: PolicyConfig,
    config_hash: String,
    epoch: String,
    original_receipt_clocks: bool,
    owner: DecisionLifecycleOwner,
    episodes: BTreeMap<EpisodeKey, Episode>,
    history: Vec<DecisionLifecycleRecord>,
    evaluations: BTreeMap<ContentHash, PolicyEvaluation>,
    dropped: u64,
    reconstruction: Option<PolicyReconstructionContext>,
}

/// Private inputs of the last adopted policy evaluation. This is consumed only
/// by replay reconstruction, never exported as diagnostic or public custody.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyReconstructionContext {
    pub preview: PolicyPreview,
    pub sites: Vec<MonitoredSite>,
    pub parents: Vec<ProductEnvelope>,
    pub references: Vec<ProductEnvelope>,
}
enum Context {
    Source(Box<SourcePredictionField>),
    Direct(Box<DirectMotionNowcast>),
}

fn observed_schema(schema: &str) -> bool {
    matches!(schema, direct_motion::SCHEMA | direct_motion::LIVE_SCHEMA)
}

pub fn configuration_hash(config: &PolicyConfig) -> Result<String, BackendError> {
    let mut hash = Sha256::new();
    hash.update(b"eew-site-policy-preview-config/1\0libm-0.2.16\0");
    hash.update(serde_json::to_vec(config).map_err(error)?);
    Ok(format!("{:x}", hash.finalize()))
}
fn hash(value: &impl Serialize) -> Result<ContentHash, BackendError> {
    Ok(ContentHash::from_bytes(
        Sha256::digest(serde_json::to_vec(value).map_err(error)?).into(),
    ))
}
pub fn site_identity(site_id: &str) -> Result<ContentHash, BackendError> {
    hash(&("private-site/1", site_id))
}
fn limits() -> Result<DecisionLifecycleLimits, BackendError> {
    DecisionLifecycleLimits::new(MAX_EPISODES, 1, 4, 0).map_err(error)
}
fn error(value: impl std::fmt::Display) -> BackendError {
    crate::site::SiteRegistryError::Projection {
        reason: value.to_string(),
    }
    .into()
}

impl Runtime {
    pub(crate) fn recorded_context(&self) -> Option<&PolicyReconstructionContext> {
        self.reconstruction.as_ref()
    }
    pub(crate) fn retain_recorded_context(&mut self, context: PolicyReconstructionContext) {
        self.reconstruction = Some(context);
    }
    /// Resume the same modeled replay clock, never a host-clock delivery owner.
    /// The caller must independently bind the recorded rows to reconstructed
    /// scientific inputs and the current private-site configuration.
    pub(crate) fn restore(
        config: PolicyConfig,
        epoch: &str,
        preview: &PolicyPreview,
    ) -> Result<Self, BackendError> {
        if preview.uses_original_receipt_clocks() {
            return Err(error(
                "original receipt replay requires its verified run inputs",
            ));
        }
        let mut runtime = Self::new(config, epoch, preview.evidence_class)?;
        if runtime.config != preview.config {
            return Err(error("reconstruction policy configuration mismatch"));
        }
        let owner = preview
            .recorded_owner()?
            .ok_or_else(|| error("reconstruction requires an evaluated policy checkpoint"))?;
        if owner.authority_sha256() != runtime.owner.authority_sha256()
            || owner.recorded_clock_epoch_sha256() != runtime.owner.recorded_clock_epoch_sha256()
        {
            return Err(error("reconstruction replay authority or clock mismatch"));
        }
        let mut represented = BTreeSet::new();
        for row in &preview.rows {
            let Some(decision) = row.decision else {
                continue;
            };
            if !represented.insert(decision.decision_id.sequence) {
                return Err(error("reconstruction repeats a policy decision"));
            }
            let evaluation = &row.evaluation;
            let profile = runtime
                .config
                .profiles
                .iter()
                .find(|p| p.policy_id == evaluation.policy_id)
                .ok_or_else(|| error("reconstruction policy missing"))?;
            let record = owner
                .record(decision.decision_id)
                .ok_or_else(|| error("reconstruction decision missing"))?;
            if record.basis.targets
                != vec![DecisionTargetRef {
                    identity_sha256: site_identity(&evaluation.site_id)?,
                    snapshot_sha256: hash(&(
                        "conditional-redacted-site/1",
                        &evaluation.site_id,
                        evaluation.site_revision,
                    ))?,
                }]
                || !record.basis.event_refs.is_empty()
                || !profile.levels.iter().any(|l| l.ordinal == record.level)
            {
                return Err(error("reconstruction decision target or level mismatch"));
            }
            runtime.episodes.insert(
                (
                    profile.policy_id.clone(),
                    evaluation.site_id.clone(),
                    evaluation.site_revision,
                    evaluation.parent_product_id.clone(),
                ),
                Episode {
                    decision,
                    signal: signal(profile, evaluation)?,
                    evaluation: evaluation.clone(),
                },
            );
        }
        if owner
            .records()
            .any(|r| !represented.contains(&r.identity.decision_id.sequence))
        {
            return Err(error(
                "reconstruction checkpoint contains an unbound decision",
            ));
        }
        runtime.owner = owner;
        runtime.history = preview.history.clone();
        runtime.dropped = preview.dropped_history_records;
        for row in &preview.rows {
            runtime
                .evaluations
                .insert(row.evaluation_sha256, row.evaluation.clone());
        }
        Ok(runtime)
    }

    pub(crate) fn new(
        config: PolicyConfig,
        epoch: &str,
        evidence_class: EvidenceClass,
    ) -> Result<Self, BackendError> {
        Self::new_with_clock_basis(config, epoch, evidence_class, false)
    }

    pub(super) fn new_with_clock_basis(
        config: PolicyConfig,
        epoch: &str,
        evidence_class: EvidenceClass,
        original_receipt_clocks: bool,
    ) -> Result<Self, BackendError> {
        config.validate().map_err(error)?;
        let config_hash = configuration_hash(&config)?;
        let authority = hash(&(
            "site-policy-replay-authority/1",
            epoch,
            &config_hash,
            evidence_class,
        ))?;
        let clock_epoch = hash(&("site-policy-replay-clock/1", epoch))?;
        Ok(Self {
            config,
            config_hash,
            epoch: epoch.to_owned(),
            original_receipt_clocks,
            owner: DecisionLifecycleOwner::new(authority, clock_epoch, evidence_class, limits()?),
            episodes: BTreeMap::new(),
            history: Vec::new(),
            evaluations: BTreeMap::new(),
            dropped: 0,
            reconstruction: None,
        })
    }
    pub(crate) fn matches(
        &self,
        config: &PolicyConfig,
        epoch: &str,
        evidence_class: EvidenceClass,
    ) -> bool {
        &self.config == config
            && self.epoch == epoch
            && self.owner.evidence_class() == evidence_class
    }

    pub(super) fn expiry_due(&self, reading: ClockReading) -> bool {
        self.owner.records().any(|record| {
            !record.state.is_terminal()
                && (reading.monotonic >= record.expires_at_monotonic
                    || self.original_receipt_clocks && utc_lease_remaining(record, reading) == 0)
        })
    }
    fn apply(
        &mut self,
        command: DecisionLifecycleCommand,
        clock: ClockReading,
    ) -> Result<Vec<DecisionLifecycleRecord>, BackendError> {
        let records = self.owner.apply_at(command, clock).map_err(error)?;
        self.history.extend(records.iter().cloned());
        if self.history.len() > MAX_HISTORY {
            let excess = self.history.len() - MAX_HISTORY;
            self.history.drain(..excess);
            self.dropped = self
                .dropped
                .checked_add(excess as u64)
                .ok_or_else(|| error("preview history counter overflow"))?;
        }
        Ok(records)
    }

    fn expire_through(&mut self, clock: ClockReading) -> Result<(), BackendError> {
        // This owner uses modeled replay UTC/position, so service each known
        // deadline in that domain before evaluating the next visited input cut.
        // Host-clock delivery continues to record its actual servicing time.
        while let Some(deadline) = self
            .owner
            .records()
            .filter(|record| !record.state.is_terminal())
            .map(|record| record.expires_at_monotonic)
            .filter(|deadline| *deadline <= clock.monotonic)
            .min()
        {
            let elapsed =
                i64::try_from(clock.monotonic.nanos() - deadline.nanos()).map_err(error)?;
            let utc = clock
                .utc
                .utc()
                .unix_nanos()
                .checked_sub(elapsed)
                .ok_or_else(|| error("replay expiry UTC overflow"))?;
            self.apply(
                DecisionLifecycleCommand::ExpireDue,
                ClockReading {
                    utc: ServerReceiptTimestamp::new(
                        eew_domain::UtcTimestamp::from_unix_nanos(utc).map_err(error)?,
                    ),
                    monotonic: deadline,
                },
            )?;
        }
        self.apply(DecisionLifecycleCommand::ExpireDue, clock)?;
        Ok(())
    }

    /// Advance only the bounded owner. The caller must retain a rollback snapshot
    /// until the final preview and evaluation custody have both been admitted.
    pub(crate) fn step(
        &mut self,
        store: &ProductStore,
        sites: &[&MonitoredSite],
        now: ProtocolTimestamp,
        position: u64,
    ) -> Result<Option<Vec<PreviewRow>>, BackendError> {
        // Scientific operators use binary64 seconds; original integer replay
        // stamps remain authoritative for identity and lifecycle deadlines.
        #[allow(clippy::cast_precision_loss)]
        let replay_time_s = position as f64 / 1e9;
        let clock = ClockReading {
            utc: ServerReceiptTimestamp::new(now.utc()),
            monotonic: MonotonicTimestamp::from_nanos(position),
        };
        if self.original_receipt_clocks {
            self.apply(DecisionLifecycleCommand::ExpireDue, clock)?;
            self.cancel_elapsed_utc_leases(clock)?;
        } else {
            self.expire_through(clock)?;
        }
        let mut contexts = BTreeMap::new();
        for e in store.products() {
            if !e.lifecycle.is_current() || e.expiry_utc.is_none_or(|t| t <= now) {
                continue;
            }
            let context = match e.payload_schema_version.as_str() {
                eew_products::source_prediction::FIELD_SCHEMA => {
                    serde_json::from_value::<SourcePredictionField>(e.payload.clone())
                        .ok()
                        .filter(|f| {
                            f.validate().is_ok()
                                && f.product_id == e.product_id.as_str()
                                && u64::from(f.revision) == e.revision.get()
                        })
                        .map(|f| Context::Source(Box::new(f)))
                }
                direct_motion::SCHEMA | direct_motion::LIVE_SCHEMA => {
                    serde_json::from_value::<DirectMotionNowcast>(e.payload.clone())
                        .ok()
                        .filter(|f| {
                            f.validate().is_ok()
                                && f.schema_version == e.payload_schema_version
                                && f.product_id == e.product_id.as_str()
                                && f.revision == e.revision.get()
                        })
                        .map(|f| Context::Direct(Box::new(f)))
                }
                _ => None,
            };
            if let Some(context) = context {
                contexts.insert(e.product_id.as_str().to_owned(), context);
            }
        }
        let mut jobs = Vec::new();
        'sites: for site in sites {
            let reference_id = identity(&format!("site-motion/{}", site.site_id))?;
            let Some(raw) = store.get(&reference_id) else {
                continue;
            };
            let Ok(reference) = serde_json::from_value::<NominalSiteMotion>(raw.payload.clone())
            else {
                continue;
            };
            if reference.validate().is_err()
                || reference.site_revision != site.revision.get()
                || !site.active
            {
                continue;
            }
            let target =
                GeoPoint::new(site.latitude_degrees, site.longitude_degrees, 0.0).map_err(error)?;
            let reference_hash = hash(&raw.payload)?.to_hex();
            for profile in &self.config.profiles {
                for track in &reference.tracks {
                    let compatible = match profile.rule {
                        PolicyRule::ObservedFiniteWindow => observed_schema(&track.parent_schema),
                        PolicyRule::ConditionalSource { .. } => {
                            track.parent_schema == eew_products::source_prediction::FIELD_SCHEMA
                        }
                    };
                    let measure = if profile.measure == MotionMeasure::Pga {
                        Measure::Pga
                    } else {
                        Measure::Pgv
                    };
                    if !compatible || track.measure != measure {
                        continue;
                    }
                    let source = match contexts.get(&track.parent_product_id) {
                        Some(Context::Source(f)) => Some(f.as_ref()),
                        _ => None,
                    };
                    let direct = match contexts.get(&track.parent_product_id) {
                        Some(Context::Direct(f)) => Some(f.as_ref()),
                        _ => None,
                    };
                    let score = evaluate_track(
                        profile,
                        &reference,
                        track,
                        &EvaluationContext {
                            source,
                            direct,
                            target: &target,
                            now_unix_nanos: now.unix_nanos(),
                            replay_time_s,
                            evidence_class: self.owner.evidence_class(),
                        },
                    );
                    let evaluation = PolicyEvaluation {
                        site_id: site.site_id.as_str().to_owned(),
                        site_revision: site.revision.get(),
                        policy_id: profile.policy_id.clone(),
                        policy_sha256: hash(profile)?,
                        parent_product_id: track.parent_product_id.clone(),
                        parent_revision: track.parent_revision,
                        parent_schema: track.parent_schema.clone(),
                        parent_payload_sha256: track.parent_payload_sha256.clone(),
                        reference_product_id: reference.product_id.clone(),
                        reference_revision: reference.revision,
                        reference_payload_sha256: reference_hash.clone(),
                        evaluated_replay_nanos: position,
                        evaluated_unix_nanos: now.unix_nanos(),
                        score,
                    };
                    let lease = track
                        .parent_expiry_unix_nanos
                        .and_then(|t| t.checked_sub(now.unix_nanos()))
                        .and_then(|n| u64::try_from(n).ok())
                        .unwrap_or(0)
                        .min(profile.maximum_lease_nanos);
                    let mut lease = lease;
                    if let (Some(frame), PointResult::DirectMotion { cell }) =
                        (direct, &track.result)
                    {
                        let remaining = cell
                            .oldest_data_age_nanos
                            .and_then(|age| frame.config.maximum_data_age_nanos.checked_sub(age))
                            .zip(now.unix_nanos().checked_sub(reference.evaluated_unix_nanos))
                            .and_then(|(remaining, elapsed)| remaining.checked_sub(elapsed))
                            .and_then(|n| u64::try_from(n).ok())
                            .unwrap_or(0);
                        lease = lease.min(remaining);
                        if let Some(timing) = &frame.live_timing {
                            let monotonic_lease = if timing.completed_monotonic <= clock.monotonic {
                                timing.expiry_monotonic.nanos().saturating_sub(position)
                            } else {
                                0
                            };
                            lease = lease.min(monotonic_lease);
                        }
                    }
                    if let PolicyRule::ConditionalSource {
                        minimum_nominal_lead_s,
                        ..
                    } = &profile.rule
                    {
                        let remaining = evaluation
                            .score
                            .nominal_s_lead_s
                            .map(|v| floor_nonnegative_nanos(v - minimum_nominal_lead_s))
                            .unwrap_or(0);
                        lease = lease.min(remaining);
                    }
                    jobs.push((profile.clone(), evaluation, lease));
                    if jobs.len() > MAX_EPISODES {
                        break 'sites;
                    }
                }
            }
        }
        if jobs.len() > MAX_EPISODES {
            Ok(None)
        } else {
            self.evaluate_jobs(jobs, clock).map(Some)
        }
    }

    /// Candidate state is adopted only after its complete bounded output fits.
    pub(crate) fn product(
        &mut self,
        store: &ProductStore,
        sites: &[&MonitoredSite],
        producer: &ProducerIdentity,
        now: ProtocolTimestamp,
        position: u64,
        budget: usize,
    ) -> Result<Option<ProductEnvelope>, BackendError> {
        let mut candidate = self.clone();
        let rows = candidate.step(store, sites, now, position)?;
        let id = identity(&format!(
            "site-policy-preview/{}",
            self.owner.authority_sha256().to_hex()
        ))?;
        let previous = store.get(&id);
        let revision = previous.map_or(Ok(Revision::FIRST), |e| {
            e.revision.next().ok_or(BackendError::StreamEpochExhausted)
        })?;
        let mut payload = PolicyPreview {
            schema_version: PREVIEW_SCHEMA.to_owned(),
            product_id: id.as_str().to_owned(),
            revision: revision.get(),
            evaluated_replay_nanos: position,
            evaluated_unix_nanos: now.unix_nanos(),
            configuration_sha256: self.config_hash.clone(),
            config: self.config.clone(),
            scope: PreviewScope::Evaluated,
            evidence_class: self.owner.evidence_class(),
            rows: Vec::new(),
            checkpoint: None,
            history: Vec::new(),
            dropped_history_records: self.dropped,
            experimental: true,
            warning_capability: false,
            protective_action_capability: false,
            qualification: if self.original_receipt_clocks {
                ORIGINAL_RECEIPT_QUALIFICATION
            } else {
                QUALIFICATION
            }
            .to_owned(),
        };
        if let Some(rows) = rows {
            payload.rows = rows;
            payload.checkpoint = Some(
                String::from_utf8(candidate.owner.checkpoint_bytes().map_err(error)?)
                    .map_err(error)?,
            );
            payload.history = candidate.history.clone();
            payload.dropped_history_records = candidate.dropped;
        } else {
            payload.scope = PreviewScope::CapacityExceeded;
        }
        let mut envelope = output(producer, now, revision, &payload)?;
        if serde_json::to_vec(&envelope).map_err(error)?.len() > budget {
            payload.scope = PreviewScope::MessageBudgetExceeded;
            payload.rows.clear();
            payload.checkpoint = None;
            payload.history.clear();
            envelope = output(producer, now, revision, &payload)?;
            if serde_json::to_vec(&envelope).map_err(error)?.len() > budget {
                return Ok(None);
            }
        }
        if let Some(previous) = previous {
            payload.revision = previous.revision.get();
            if serde_json::to_value(&payload).map_err(error)? == previous.payload {
                return Ok(None);
            }
        }
        if payload.scope == PreviewScope::Evaluated {
            payload.revision = revision.get();
            let parents: BTreeSet<_> = payload
                .rows
                .iter()
                .map(|r| r.evaluation.parent_product_id.as_str())
                .collect();
            let references: BTreeSet<_> = payload
                .rows
                .iter()
                .map(|r| r.evaluation.reference_product_id.as_str())
                .collect();
            candidate.reconstruction = Some(PolicyReconstructionContext {
                preview: payload.clone(),
                sites: sites.iter().map(|s| (*s).clone()).collect(),
                parents: store
                    .products()
                    .into_iter()
                    .filter(|p| parents.contains(p.product_id.as_str()))
                    .cloned()
                    .collect(),
                references: store
                    .products()
                    .into_iter()
                    .filter(|p| references.contains(p.product_id.as_str()))
                    .cloned()
                    .collect(),
            });
            *self = candidate;
        }
        Ok(Some(envelope))
    }

    fn cancel_unavailable(
        &mut self,
        record: DecisionLifecycleRecord,
        mut evaluation: PolicyEvaluation,
        clock: ClockReading,
    ) -> Result<(), BackendError> {
        let mut basis = record.basis;
        if evaluation.parent_schema == direct_motion::LIVE_SCHEMA {
            evaluation.evaluated_replay_nanos = clock.monotonic.nanos();
            evaluation.evaluated_unix_nanos = clock.utc.utc().unix_nanos();
            evaluation.score = PolicyScore::unavailable(
                super::ConditionUnavailable::InputLeaseUnavailable,
                &evaluation.score.units,
            );
            basis.evaluation_sha256 = hash(&evaluation)?;
            self.evaluations.insert(basis.evaluation_sha256, evaluation);
        } else {
            basis.evaluation_sha256 =
                hash(&("site-policy-input-unavailable/1", &evaluation, clock))?;
        }
        self.apply(
            DecisionLifecycleCommand::Cancel {
                expected: record.identity,
                basis,
            },
            clock,
        )?;
        Ok(())
    }

    fn cancel_elapsed_utc_leases(&mut self, clock: ClockReading) -> Result<(), BackendError> {
        let elapsed = self
            .owner
            .records()
            .filter(|record| !record.state.is_terminal() && utc_lease_remaining(record, clock) == 0)
            .cloned()
            .collect::<Vec<_>>();
        for record in elapsed {
            let evaluation = self
                .evaluations
                .get(&record.basis.evaluation_sha256)
                .cloned()
                .ok_or_else(|| error("original receipt decision evaluation missing"))?;
            self.cancel_unavailable(record, evaluation, clock)?;
        }
        Ok(())
    }

    fn input_lease_was_withdrawn(&self, evaluation: &PolicyEvaluation) -> bool {
        // The bounded history also retains original evidence when its episode
        // was pruned after a newer grid or a gap. A repeat is not fresh input.
        self.history
            .iter()
            .filter(|record| record.action == DecisionAction::Cancel)
            .filter_map(|record| self.evaluations.get(&record.basis.evaluation_sha256))
            .any(|previous| {
                previous.score.unavailable
                    == Some(super::ConditionUnavailable::InputLeaseUnavailable)
                    && previous.site_id == evaluation.site_id
                    && previous.site_revision == evaluation.site_revision
                    && previous.policy_sha256 == evaluation.policy_sha256
                    && previous.parent_product_id == evaluation.parent_product_id
                    && previous.parent_revision == evaluation.parent_revision
                    && previous.parent_payload_sha256 == evaluation.parent_payload_sha256
            })
    }

    fn evaluate_jobs(
        &mut self,
        jobs: Vec<(PolicyProfile, PolicyEvaluation, u64)>,
        clock: ClockReading,
    ) -> Result<Vec<PreviewRow>, BackendError> {
        let mut rows = Vec::new();
        let seen: BTreeSet<_> = jobs
            .iter()
            .map(|(p, e, _)| {
                (
                    p.policy_id.clone(),
                    e.site_id.clone(),
                    e.site_revision,
                    e.parent_product_id.clone(),
                )
            })
            .collect();
        for key in self
            .episodes
            .keys()
            .filter(|k| !seen.contains(*k))
            .cloned()
            .collect::<Vec<_>>()
        {
            let episode = self
                .episodes
                .remove(&key)
                .ok_or_else(|| error("preview episode missing"))?;
            if let Some(record) = self
                .owner
                .record(episode.decision.decision_id)
                .filter(|r| !r.state.is_terminal())
                .cloned()
            {
                self.cancel_unavailable(record, episode.evaluation, clock)?;
            }
            if let Some(record) = self.owner.record(episode.decision.decision_id).cloned() {
                self.apply(
                    DecisionLifecycleCommand::PruneTerminal {
                        expected: record.identity,
                    },
                    clock,
                )?;
            }
        }

        for (profile, mut evaluation, lease) in jobs {
            let key = (
                profile.policy_id.clone(),
                evaluation.site_id.clone(),
                evaluation.site_revision,
                evaluation.parent_product_id.clone(),
            );
            let previous = self.episodes.get(&key).cloned();
            let record = previous
                .as_ref()
                .and_then(|e| self.owner.record(e.decision.decision_id))
                .cloned();
            let live = record.as_ref().filter(|r| !r.state.is_terminal());
            let signal = signal(&profile, &evaluation)?;
            // Rebinding a current-clock reference is not fresh scientific input.
            // Preserve its deadline until the parent, site or profile changes.
            let lease = match (previous.as_ref(), live) {
                (Some(previous), Some(record)) if previous.signal == signal => {
                    let remaining = record
                        .expires_at_monotonic
                        .nanos()
                        .saturating_sub(clock.monotonic.nanos());
                    let remaining = if self.original_receipt_clocks {
                        remaining.min(utc_lease_remaining(record, clock))
                    } else {
                        remaining
                    };
                    lease.min(remaining)
                }
                _ => lease,
            };
            if self.original_receipt_clocks && self.input_lease_was_withdrawn(&evaluation) {
                evaluation.score = PolicyScore::unavailable(
                    super::ConditionUnavailable::InputLeaseUnavailable,
                    &evaluation.score.units,
                );
            }
            let score = if lease > 0 {
                evaluation.score.value
            } else {
                None
            };
            let desired = profile.level_for(score, live.map(|r| r.level));
            let evaluation_hash = hash(&evaluation)?;
            let mut evidence_refs = vec![
                ContentHash::from_hex(&evaluation.parent_payload_sha256).map_err(error)?,
                ContentHash::from_hex(&evaluation.reference_payload_sha256).map_err(error)?,
            ];
            evidence_refs.sort_unstable();
            evidence_refs.dedup();
            let basis = DecisionBasis {
                policy_sha256: evaluation.policy_sha256,
                evaluation_sha256: evaluation_hash,
                policy_class: profile.policy_class,
                targets: vec![DecisionTargetRef {
                    identity_sha256: site_identity(&evaluation.site_id)?,
                    snapshot_sha256: hash(&(
                        "conditional-redacted-site/1",
                        &evaluation.site_id,
                        evaluation.site_revision,
                    ))?,
                }],
                evidence_refs,
                event_refs: vec![],
            };
            let command = match (live, desired) {
                (Some(record), Some(level))
                    if record.basis == basis
                        && record.level == level
                        && position_deadline(clock, lease)
                            == Some(record.expires_at_monotonic.nanos()) =>
                {
                    None
                }
                (Some(record), Some(level)) => Some(DecisionLifecycleCommand::Revise {
                    expected: record.identity,
                    action: if level > record.level {
                        DecisionAction::Escalate
                    } else if level < record.level {
                        DecisionAction::Downgrade
                    } else {
                        DecisionAction::Update
                    },
                    draft: DecisionDraft {
                        basis,
                        level,
                        lease: DurationNanos::from_nanos(lease),
                    },
                }),
                (Some(record), None) => Some(DecisionLifecycleCommand::Cancel {
                    expected: record.identity,
                    basis,
                }),
                (None, Some(level)) if previous.as_ref().is_none_or(|p| p.signal != signal) => {
                    if let Some(record) = record.as_ref() {
                        self.apply(
                            DecisionLifecycleCommand::PruneTerminal {
                                expected: record.identity,
                            },
                            clock,
                        )?;
                    }
                    Some(DecisionLifecycleCommand::Issue(DecisionDraft {
                        basis,
                        level,
                        lease: DurationNanos::from_nanos(lease),
                    }))
                }
                _ => None,
            };
            let decision = if let Some(command) = command {
                self.evaluations.insert(evaluation_hash, evaluation.clone());
                self.apply(command, clock)?.last().map(|r| r.identity)
            } else {
                record
                    .as_ref()
                    .map(|r| r.identity)
                    .or_else(|| previous.as_ref().map(|p| p.decision))
            };
            if let Some(decision) = decision {
                self.episodes.insert(
                    key,
                    Episode {
                        decision,
                        signal,
                        evaluation: evaluation.clone(),
                    },
                );
            }
            rows.push(PreviewRow {
                evaluation,
                evaluation_sha256: evaluation_hash,
                desired_level: desired,
                decision,
            });
        }
        let referenced: BTreeSet<_> = self
            .owner
            .records()
            .chain(self.history.iter())
            .map(|r| r.basis.evaluation_sha256)
            .collect();
        self.evaluations
            .retain(|digest, _| referenced.contains(digest));
        Ok(rows)
    }
}
fn signal(
    profile: &PolicyProfile,
    evaluation: &PolicyEvaluation,
) -> Result<ContentHash, BackendError> {
    hash(&(
        profile,
        &evaluation.site_id,
        evaluation.site_revision,
        &evaluation.parent_product_id,
        evaluation.parent_revision,
        &evaluation.parent_payload_sha256,
    ))
}
fn utc_lease_remaining(record: &DecisionLifecycleRecord, clock: ClockReading) -> u64 {
    let committed = record
        .expires_at_monotonic
        .nanos()
        .saturating_sub(record.generated_at_monotonic.nanos());
    let elapsed = clock
        .utc
        .utc()
        .unix_nanos()
        .checked_sub(record.generated_at_utc.utc().unix_nanos())
        .and_then(|delta| u64::try_from(delta).ok())
        .unwrap_or(u64::MAX);
    committed.saturating_sub(elapsed)
}

fn position_deadline(clock: ClockReading, lease: u64) -> Option<u64> {
    clock.monotonic.nanos().checked_add(lease)
}
// Floor a finite nonnegative nominal duration so rounding cannot extend it.
// The cast saturates; callers also cap it by their <=60-second policy lease.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub(super) fn floor_nonnegative_nanos(seconds: f64) -> u64 {
    if !seconds.is_finite() || seconds <= 0.0 {
        return 0;
    }
    (seconds * 1e9) as u64
}
pub(crate) fn output(
    producer: &ProducerIdentity,
    now: ProtocolTimestamp,
    revision: Revision,
    payload: &PolicyPreview,
) -> Result<ProductEnvelope, BackendError> {
    payload.recorded_owner()?;
    let mut producer = producer.clone();
    producer.component = "eew-backend/development-site-policy".to_owned();
    producer.configuration_sha256 =
        Sha256Hex::parse(&payload.configuration_sha256).map_err(error)?;
    crate::scenario::envelope(
        &producer,
        now,
        &payload.product_id,
        ProductKind::ExperimentalDecision,
        PREVIEW_SCHEMA,
        revision,
        Lifecycle::Active,
        vec![],
        serde_json::to_value(payload).map_err(error)?,
    )
}
