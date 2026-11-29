//! Conditional saved-site assessments from the two independently admitted regional projections.

#[cfg(test)]
mod tests;

use std::{collections::BTreeMap, path::Path, sync::Arc};

use anyhow::{Context, Result};
use eew_backend::site::policy::HostSourcePolicy;
use eew_capture::ImmutableObjectWriter;
use eew_core::{Clock, ClockReading};
use eew_domain::{MonotonicTimestamp, UtcTimestamp};
use eew_protocol::{
    Lifecycle, LineageKind, LineageReference, OpaqueId, PRODUCT_ENVELOPE_SCHEMA, ProducerIdentity,
    ProductEnvelope, ProductKind, ProtocolTimestamp, Revision, Sha256Hex,
};
use serde_json::{Value, json};

use super::{AuthorityClock, conditional_decisions, derived, hash};
use crate::source_event;

const CONFIG_NAME: &str = "regional-conditional-source-policy.json";
const JOURNAL_NAME: &str = "regional-conditional-source-policy.journal";

pub(super) struct Configuration {
    pub(super) original: Vec<u8>,
    pub(super) policy: HostSourcePolicy,
    pub(super) authority: String,
}

#[derive(Clone)]
pub(super) struct ForecastParent {
    forecast: ProductEnvelope,
    event: Arc<source_event::Emission>,
}

#[derive(Clone)]
pub(super) enum Work {
    Forecasts(Vec<ForecastParent>),
    Arrivals(Option<Box<ProductEnvelope>>),
    ParentClosed,
}

impl derived::Input for Work {
    fn accounted_bytes(&self) -> Result<usize> {
        match self {
            Self::Forecasts(heads) => heads.iter().try_fold(0_usize, |bytes, head| {
                Ok(bytes
                    .saturating_add(serde_json::to_vec(&head.forecast)?.len())
                    .saturating_add(serde_json::to_vec(&head.event.source)?.len())
                    .saturating_add(serde_json::to_vec(&head.event.hypothesis)?.len()))
            }),
            Self::Arrivals(Some(head)) => {
                derived::product_bytes(std::slice::from_ref(head.as_ref()))
            }
            Self::Arrivals(None) | Self::ParentClosed => Ok(0),
        }
    }
}

#[derive(Clone)]
pub(super) struct Parents {
    dispatch: derived::Dispatch<Work>,
    site: OpaqueId,
    measure: Value,
}

impl Parents {
    pub(super) fn forecasts(
        &self,
        heads: &BTreeMap<OpaqueId, ProductEnvelope>,
        originals: &BTreeMap<OpaqueId, (Revision, Arc<source_event::Emission>)>,
    ) {
        self.dispatch.offer(Work::Forecasts(
            heads
                .values()
                .filter(|head| head.payload["measure"] == self.measure)
                .filter_map(|head| {
                    let (revision, event) = originals.get(&head.product_id)?;
                    (*revision == head.revision).then(|| ForecastParent {
                        forecast: head.clone(),
                        event: event.clone(),
                    })
                })
                .collect(),
        ));
    }

    pub(super) fn arrivals(&self, heads: &BTreeMap<OpaqueId, ProductEnvelope>) {
        self.dispatch.offer(Work::Arrivals(
            heads
                .values()
                .find(|head| head.payload["site_id"] == self.site.as_str())
                .map(|head| Box::new(head.clone())),
        ));
    }

    pub(super) fn closed(&self) {
        self.dispatch.offer(Work::ParentClosed);
    }
}

pub(super) struct Run {
    assessments: derived::Run<Assessments>,
    decisions: conditional_decisions::Run,
}

impl Run {
    pub(super) async fn finish(self, parents_closed: bool) -> Value {
        if !parents_closed {
            self.assessments
                .dispatch
                .status
                .fail("regional conditional policy parents unconfirmed or failed");
        }
        let mut result = self.assessments.finish().await;
        let closed = parents_closed
            && result["journal_terminal_state"] == "closed"
            && result["failure"].is_null();
        let declaration = self.decisions.declaration.clone();
        result["signed_decisions"] = self.decisions.finish(closed).await;
        result["signed_decisions"]["declaration"] = declaration;
        result
    }
}

pub(super) fn start(
    root: &Path,
    minimum_free: u64,
    mut producer: ProducerIdentity,
    config: Configuration,
    started: ClockReading,
    clock: Arc<AuthorityClock>,
    inspection: Option<
        tokio::sync::watch::Sender<Option<eew_backend::site::policy::source_inspection::Readback>>,
    >,
) -> Result<(Run, Parents)> {
    let original_hash = hash(&config.original);
    let mut original = ImmutableObjectWriter::create(root, CONFIG_NAME)?;
    original.write(&config.original)?;
    original.promote()?;
    producer.component = "eewd/regional-conditional-source-policy".to_owned();
    producer.configuration_sha256 = Sha256Hex::parse(&original_hash).map_err(anyhow::Error::msg)?;
    let site = config.policy.site().site_id.clone();
    let measure = serde_json::to_value(config.policy.measure())?;
    let mut selection = derived::declaration(JOURNAL_NAME);
    selection["original_configuration"] = json!(CONFIG_NAME);
    selection["original_configuration_sha256"] = json!(original_hash);
    selection["authority"] = json!(config.authority);
    selection["target_snapshot_sha256"] = json!(config.policy.target().snapshot_sha256);
    let decisions = conditional_decisions::Run::start(
        root,
        minimum_free,
        &config.authority,
        &config.original,
        &config.policy,
        started,
        clock.clone(),
        inspection,
    )?;
    selection["signed_decisions"] = decisions.declaration.clone();
    let assessments = derived::Run::start(
        root,
        derived::journal_storage(minimum_free, None),
        Assessments {
            policy: config.policy,
            producer,
            forecasts: Vec::new(),
            arrivals: None,
            evaluated: BTreeMap::new(),
            heads: BTreeMap::new(),
            closed: false,
            paired_assessments: 0,
            scored_assessments: 0,
            decisions: decisions.dispatch.clone(),
        },
        started,
        clock,
        json!({"selection":selection}),
        None,
    )?;
    let parents = Parents {
        dispatch: assessments.dispatch.clone(),
        site,
        measure,
    };
    Ok((
        Run {
            assessments,
            decisions,
        },
        parents,
    ))
}

pub(super) struct Assessments {
    policy: HostSourcePolicy,
    producer: ProducerIdentity,
    forecasts: Vec<ForecastParent>,
    arrivals: Option<Box<ProductEnvelope>>,
    evaluated: BTreeMap<OpaqueId, (Revision, Revision)>,
    heads: BTreeMap<OpaqueId, ProductEnvelope>,
    closed: bool,
    paired_assessments: u64,
    scored_assessments: u64,
    decisions: conditional_decisions::Dispatch,
}

impl derived::Track for Assessments {
    type Input = Work;
    const NAME: &'static str = "conditional source policy";
    const UPDATE: &'static str = "native_conditional_source_policy_update";
    const JOURNAL_FILE: &'static str = "regional-conditional-source-policy.jsonl";
    const ADMISSION_CLOCK: &'static str = "parent_dispatch_clock";

    fn update(&mut self, work: Option<&Work>, clock: &dyn Clock) -> Result<Vec<ProductEnvelope>> {
        match work {
            Some(Work::Forecasts(heads)) if !self.closed => self.forecasts.clone_from(heads),
            Some(Work::Arrivals(head)) if !self.closed => self.arrivals.clone_from(head),
            Some(Work::ParentClosed) => {
                self.closed = true;
                self.forecasts.clear();
                self.arrivals = None;
            }
            _ => {}
        }
        let reading = clock.now()?;
        let utc = ProtocolTimestamp::from_utc(reading.utc.utc());
        self.evaluated
            .retain(|id, _| self.forecasts.iter().any(|f| f.forecast.product_id == *id));
        let mut output = Vec::new();
        let old = std::mem::take(&mut self.heads);
        for (id, current) in old {
            let still_selected = self.arrivals.as_ref().is_some_and(|arrival| {
                self.forecasts.iter().any(|f| {
                    f.forecast.product_id == id
                        && self.evaluated.get(&id) == Some(&(f.forecast.revision, arrival.revision))
                })
            });
            let live = Self::publication_expiry(&current, &[])?
                .is_some_and(|t| t > reading.monotonic)
                && current.expiry_utc.is_some_and(|t| t > utc);
            if still_selected && live {
                self.heads.insert(id, current);
            } else {
                output.push(withdraw(
                    current,
                    reading,
                    if live {
                        "regional policy input revision ended"
                    } else {
                        "regional policy assessment lease elapsed"
                    },
                )?);
            }
        }
        if let Some(arrivals) = &self.arrivals {
            for ForecastParent { forecast, event } in &self.forecasts {
                let version = (forecast.revision, arrivals.revision);
                if self.evaluated.get(&forecast.product_id) == Some(&version) {
                    continue;
                }
                self.evaluated.insert(forecast.product_id.clone(), version);
                let assessment = self.policy.assess(forecast, arrivals, reading)?;
                if assessment.source_envelope_sha256.is_none() {
                    continue;
                }
                self.paired_assessments += 1;
                self.scored_assessments += u64::from(assessment.score.value.is_some());
                let expiry = assessment
                    .valid_until_utc_nanos
                    .map(UtcTimestamp::from_unix_nanos)
                    .transpose()?
                    .map(ProtocolTimestamp::from_utc);
                let id = OpaqueId::new(
                    "product_id",
                    format!(
                        "regional.source-policy.{}",
                        hash(&serde_json::to_vec(&(
                            assessment.policy_sha256,
                            assessment.target,
                            assessment.forecast_envelope_sha256,
                            assessment.arrival_envelope_sha256
                        ))?)
                    ),
                )?;
                let parent = |product: &ProductEnvelope, digest| LineageReference {
                    kind: LineageKind::Product,
                    id: product.product_id.clone(),
                    sha256: Some(digest),
                };
                let product = ProductEnvelope {
                    schema_version: PRODUCT_ENVELOPE_SCHEMA.to_owned(),
                    payload_schema_version: assessment.schema_version.to_owned(),
                    product_id: id,
                    product_kind: ProductKind::DiagnosticEvent,
                    revision: Revision::new(1)?,
                    lifecycle: if expiry.is_some() {
                        Lifecycle::Active
                    } else {
                        Lifecycle::Expired
                    },
                    created_utc: utc,
                    effective_utc: utc,
                    expiry_utc: expiry.or(Some(utc)),
                    lineage: vec![
                        parent(forecast, assessment.forecast_envelope_sha256),
                        parent(arrivals, assessment.arrival_envelope_sha256),
                        source_event::envelope_pin(&event.source)?,
                        source_event::envelope_pin(&event.hypothesis)?,
                    ],
                    producer: self.producer.clone(),
                    status_reason: expiry
                        .is_none()
                        .then(|| "regional policy returned no current score".to_owned()),
                    canonical_content: None,
                    payload: serde_json::to_value(assessment)?,
                };
                product.validate()?;
                if product.lifecycle.is_current() {
                    self.heads
                        .insert(forecast.product_id.clone(), product.clone());
                }
                output.push(product);
            }
        }
        Ok(output)
    }

    fn publication_expiry(
        product: &ProductEnvelope,
        _batch: &[ProductEnvelope],
    ) -> Result<Option<MonotonicTimestamp>> {
        Ok(serde_json::from_value(
            product.payload["valid_until_monotonic"].clone(),
        )?)
    }

    fn admitted_batch(&self, products: &[ProductEnvelope]) {
        let mut changes = BTreeMap::new();
        for product in products {
            let [forecast, _, _, _] = product.lineage.as_slice() else {
                self.decisions
                    .status
                    .fail("conditional decision assessment parent pins differ");
                return;
            };
            let parents = if product.revision == Revision::FIRST {
                let parent = self
                    .forecasts
                    .iter()
                    .find(|item| item.forecast.product_id == forecast.id);
                let Some((forecast, arrivals)) = parent.zip(self.arrivals.as_ref()) else {
                    self.decisions
                        .status
                        .fail("conditional decision original parents unavailable");
                    return;
                };
                Some(Box::new(conditional_decisions::Parents {
                    forecast: forecast.forecast.clone(),
                    arrivals: arrivals.as_ref().clone(),
                    event: forecast.event.clone(),
                }))
            } else {
                None
            };
            // A replacement in the same admitted cut revises the existing episode.
            changes.insert(
                forecast.id.clone(),
                conditional_decisions::Change {
                    forecast_id: forecast.id.clone(),
                    assessment: product.clone(),
                    parents,
                },
            );
        }
        if !changes.is_empty() {
            self.decisions.offer(conditional_decisions::Work::Changes(
                changes.into_values().collect(),
            ));
        }
    }

    fn stopped(&self) {
        self.decisions.offer(conditional_decisions::Work::End);
    }

    fn withdraw(
        &mut self,
        confirmed: &[ProductEnvelope],
        reading: ClockReading,
        reason: &str,
    ) -> Result<Vec<ProductEnvelope>> {
        confirmed
            .iter()
            .cloned()
            .map(|product| withdraw(product, reading, reason))
            .collect()
    }

    fn summary(&self) -> Value {
        json!({"paired_assessments":self.paired_assessments,
               "scored_assessments":self.scored_assessments,"warning_capability":false})
    }
}

fn withdraw(
    mut product: ProductEnvelope,
    reading: ClockReading,
    reason: &str,
) -> Result<ProductEnvelope> {
    product.revision = product
        .revision
        .next()
        .context("regional source policy revision exhausted")?;
    product.lifecycle = Lifecycle::Expired;
    product.created_utc = ProtocolTimestamp::from_utc(reading.utc.utc());
    product.effective_utc = product.created_utc;
    product.expiry_utc = Some(product.created_utc);
    product.status_reason = Some(reason.to_owned());
    product.validate()?;
    Ok(product)
}
