//! Bounded original evaluation bodies, separate from the released preview /1.
use super::{
    BackendError, MAX_EPISODES, MAX_HISTORY, PolicyEvaluation, PolicyPreview, PreviewScope,
    Runtime, error, hash, identity, output, site_identity,
};
use eew_core::{DecisionAction, DecisionTargetRef};
use eew_domain::ContentHash;
use eew_protocol::{
    Lifecycle, MonitoredSite, ProducerIdentity, ProductEnvelope, ProductKind, ProductStore,
    ProtocolTimestamp, Revision, Sha256Hex,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const EVALUATIONS_SCHEMA: &str = "eew.product.site-policy-evaluations/1";
pub const EVALUATIONS_QUALIFICATION: &str = "experimental recorded original replay policy evaluations; original scores, policy hashes, references and clocks retained; missing legacy bodies explicit; not recomputed from later observations; no independent historical-command attestation, calibrated warning time, notifications or protective-action authority";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvaluationHistory {
    pub schema_version: String,
    pub product_id: String,
    pub revision: u64,
    pub preview_product_id: String,
    pub preview_revision: u64,
    pub preview_payload_sha256: String,
    pub evaluated_replay_nanos: u64,
    pub evaluated_unix_nanos: i64,
    pub evaluations: Vec<PolicyEvaluation>,
    pub missing_evaluation_sha256: Vec<ContentHash>,
    pub experimental: bool,
    pub warning_capability: bool,
    pub protective_action_capability: bool,
    pub qualification: String,
}

fn referenced(preview: &PolicyPreview) -> Result<BTreeSet<ContentHash>, BackendError> {
    let owner = preview
        .recorded_owner()?
        .ok_or_else(|| error("evaluation custody requires an evaluated preview"))?;
    Ok(owner
        .records()
        .chain(preview.history.iter())
        .map(|r| r.basis.evaluation_sha256)
        .collect())
}

impl EvaluationHistory {
    pub fn from_envelope(
        envelope: &ProductEnvelope,
        preview: &PolicyPreview,
    ) -> Result<Self, BackendError> {
        envelope.validate().map_err(error)?;
        let payload: Self = serde_json::from_value(envelope.payload.clone()).map_err(error)?;
        if envelope.payload_schema_version != EVALUATIONS_SCHEMA
            || envelope.product_kind != ProductKind::ExperimentalDecision
            || envelope.product_id.as_str() != payload.product_id
            || envelope.revision.get() != payload.revision
            || envelope.lifecycle != Lifecycle::Active
            || envelope.expiry_utc.is_some()
            || envelope.created_utc != envelope.effective_utc
            || envelope.effective_utc.unix_nanos() != payload.evaluated_unix_nanos
            || envelope.producer.configuration_sha256.to_hex() != preview.configuration_sha256
        {
            return Err(error("original evaluation envelope binding mismatch"));
        }
        payload.validate_against(preview)?;
        Ok(payload)
    }
    /// Bind recorded bodies to original decision hashes, without evaluating a
    /// later signal, current site geometry, lease or warning action.
    pub fn validate_against(&self, preview: &PolicyPreview) -> Result<(), BackendError> {
        let required = referenced(preview)?;
        if self.schema_version != EVALUATIONS_SCHEMA
            || self.product_id
                != format!(
                    "site-policy-evaluations/{}",
                    preview
                        .product_id
                        .strip_prefix("site-policy-preview/")
                        .ok_or_else(|| error("preview authority missing"))?
                )
            || self.revision == 0
            || self.preview_product_id != preview.product_id
            || self.preview_revision != preview.revision
            || self.preview_payload_sha256
                != hash(&serde_json::to_value(preview).map_err(error)?)?.to_hex()
            || self.evaluated_replay_nanos != preview.evaluated_replay_nanos
            || self.evaluated_unix_nanos != preview.evaluated_unix_nanos
            || self.evaluations.len() > MAX_HISTORY + MAX_EPISODES
            || self.missing_evaluation_sha256.len() > MAX_HISTORY + MAX_EPISODES
            || !self.experimental
            || self.warning_capability
            || self.protective_action_capability
            || self.qualification != EVALUATIONS_QUALIFICATION
        {
            return Err(error("invalid original evaluation custody header"));
        }
        let mut held = BTreeSet::new();
        let owner = preview
            .recorded_owner()?
            .ok_or_else(|| error("policy owner missing"))?;
        let origin =
            i128::from(preview.evaluated_unix_nanos) - i128::from(preview.evaluated_replay_nanos);
        let original_receipts = preview.uses_original_receipt_clocks();
        for evaluation in &self.evaluations {
            let digest = hash(evaluation)?;
            let profile = preview
                .config
                .profiles
                .iter()
                .find(|p| p.policy_id == evaluation.policy_id)
                .ok_or_else(|| error("recorded evaluation profile missing"))?;
            evaluation.validate(profile)?;
            let utc = evaluation.evaluated_unix_nanos;
            let monotonic = evaluation.evaluated_replay_nanos;
            let clock_mismatch = if original_receipts {
                utc > preview.evaluated_unix_nanos
            } else {
                i128::from(utc) - i128::from(monotonic) != origin
            };
            if !required.contains(&digest)
                || !held.insert(digest)
                || monotonic > preview.evaluated_replay_nanos
                || clock_mismatch
            {
                return Err(error("original evaluation hash or replay clock mismatch"));
            }
            let mut evidence = vec![
                ContentHash::from_hex(&evaluation.parent_payload_sha256).map_err(error)?,
                ContentHash::from_hex(&evaluation.reference_payload_sha256).map_err(error)?,
            ];
            evidence.sort_unstable();
            evidence.dedup();
            for record in owner
                .records()
                .chain(preview.history.iter())
                .filter(|r| r.basis.evaluation_sha256 == digest)
            {
                let generated_utc = record.generated_at_utc.utc().unix_nanos();
                let generated_monotonic = record.generated_at_monotonic.nanos();
                // Expiry reuses its earlier assessment. Other original receipt
                // revisions carry the assessment from their exact supplied cut.
                let receipt_clock_mismatch = original_receipts
                    && (generated_utc < utc
                        || (record.action != DecisionAction::Expire
                            && (generated_utc != utc || generated_monotonic != monotonic)));
                if record.basis.policy_sha256 != evaluation.policy_sha256
                    || record.basis.policy_class != profile.policy_class
                    || record.basis.targets
                        != vec![DecisionTargetRef {
                            identity_sha256: site_identity(&evaluation.site_id)?,
                            snapshot_sha256: hash(&(
                                "conditional-redacted-site/1",
                                &evaluation.site_id,
                                evaluation.site_revision,
                            ))?,
                        }]
                    || record.basis.evidence_refs != evidence
                    || !record.basis.event_refs.is_empty()
                    || generated_monotonic < monotonic
                    || receipt_clock_mismatch
                {
                    return Err(error("original evaluation decision binding mismatch"));
                }
            }
        }
        let missing: Vec<_> = required.difference(&held).copied().collect();
        if missing != self.missing_evaluation_sha256 {
            return Err(error(
                "original evaluation missing-body accounting mismatch",
            ));
        }
        Ok(())
    }

    pub fn evaluation_for(&self, digest: ContentHash) -> Option<&PolicyEvaluation> {
        self.evaluations
            .iter()
            .find(|e| hash(*e).ok() == Some(digest))
    }
}

impl Runtime {
    pub(crate) fn restore_evaluations(
        &mut self,
        payload: &EvaluationHistory,
        preview: &PolicyPreview,
    ) -> Result<(), BackendError> {
        payload.validate_against(preview)?;
        self.evaluations = payload
            .evaluations
            .iter()
            .map(|e| Ok((hash(e)?, e.clone())))
            .collect::<Result<_, BackendError>>()?;
        Ok(())
    }

    fn evaluation_output(
        &self,
        store: &ProductStore,
        producer: &ProducerIdentity,
        now: ProtocolTimestamp,
        preview: &PolicyPreview,
    ) -> Result<ProductEnvelope, BackendError> {
        let required = referenced(preview)?;
        let held: BTreeSet<_> = self
            .evaluations
            .keys()
            .copied()
            .filter(|h| required.contains(h))
            .collect();
        let id = identity(&format!(
            "site-policy-evaluations/{}",
            self.owner.authority_sha256().to_hex()
        ))?;
        let revision = store.get(&id).map_or(Ok(Revision::FIRST), |e| {
            e.revision.next().ok_or(BackendError::StreamEpochExhausted)
        })?;
        let payload = EvaluationHistory {
            schema_version: EVALUATIONS_SCHEMA.to_owned(),
            product_id: id.as_str().to_owned(),
            revision: revision.get(),
            preview_product_id: preview.product_id.clone(),
            preview_revision: preview.revision,
            preview_payload_sha256: hash(&serde_json::to_value(preview).map_err(error)?)?.to_hex(),
            evaluated_replay_nanos: preview.evaluated_replay_nanos,
            evaluated_unix_nanos: preview.evaluated_unix_nanos,
            evaluations: held
                .iter()
                .filter_map(|h| self.evaluations.get(h))
                .cloned()
                .collect(),
            missing_evaluation_sha256: required.difference(&held).copied().collect(),
            experimental: true,
            warning_capability: false,
            protective_action_capability: false,
            qualification: EVALUATIONS_QUALIFICATION.to_owned(),
        };
        payload.validate_against(preview)?;
        let mut producer = producer.clone();
        producer.component = "eew-backend/site-policy-evaluations".to_owned();
        producer.configuration_sha256 = Sha256Hex::parse(&self.config_hash).map_err(error)?;
        crate::scenario::envelope(
            &producer,
            now,
            id.as_str(),
            ProductKind::ExperimentalDecision,
            EVALUATIONS_SCHEMA,
            revision,
            Lifecycle::Active,
            Vec::new(),
            serde_json::to_value(payload).map_err(error)?,
        )
    }

    /// Admit the original preview and evaluation custody as one bounded cut.
    pub(crate) fn products(
        &mut self,
        store: &ProductStore,
        sites: &[&MonitoredSite],
        producer: &ProducerIdentity,
        now: ProtocolTimestamp,
        position: u64,
        publication_budget: (usize, usize),
    ) -> Result<Vec<ProductEnvelope>, BackendError> {
        let (budget, capacity) = publication_budget;
        if capacity == 0 {
            return Ok(Vec::new());
        }
        let mut candidate = self.clone();
        let Some(mut preview_envelope) =
            candidate.product(store, sites, producer, now, position, budget)?
        else {
            return Ok(Vec::new());
        };
        let mut preview: PolicyPreview =
            serde_json::from_value(preview_envelope.payload.clone()).map_err(error)?;
        if preview.scope != PreviewScope::Evaluated {
            return Ok(vec![preview_envelope]);
        }
        let custody = candidate.evaluation_output(store, producer, now, &preview)?;
        if capacity < 2
            || serde_json::to_vec(&preview_envelope)
                .map_err(error)?
                .len()
                .saturating_add(serde_json::to_vec(&custody).map_err(error)?.len())
                > budget
        {
            preview.scope = PreviewScope::MessageBudgetExceeded;
            preview.rows.clear();
            preview.history.clear();
            preview.checkpoint = None;
            preview_envelope = output(
                producer,
                now,
                Revision::new(preview.revision).map_err(error)?,
                &preview,
            )?;
            return Ok(
                (serde_json::to_vec(&preview_envelope).map_err(error)?.len() <= budget)
                    .then_some(preview_envelope)
                    .into_iter()
                    .collect(),
            );
        }
        *self = candidate;
        Ok(vec![preview_envelope, custody])
    }
}
