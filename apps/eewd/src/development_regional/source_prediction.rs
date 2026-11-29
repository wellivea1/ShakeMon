//! Conditional motion from the original source revisions admitted to the regional journal.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::Result;
use eew_backend::source::{
    live,
    prediction::{
        self, RegionalPrediction, RegionalPredictionReceiver, RegionalPredictionRequest,
        RegionalPredictionSender,
    },
};
use eew_capture::ImmutableObjectWriter;
use eew_core::{Clock, ClockReading};
use eew_domain::MonotonicTimestamp;
use eew_protocol::{OpaqueId, ProductEnvelope, ProductKind, ProtocolTimestamp, Revision};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{AuthorityClock, conditional_policy, derived, hash};
use crate::{recorded_regional::read_track_configuration, source_event};

const CONFIG_NAME: &str = "regional-source-prediction-config.json";
const JOURNAL_NAME: &str = "regional-source-prediction.journal";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Selection {
    path: PathBuf,
    sha256: String,
}

pub(super) struct Configuration {
    bytes: Vec<u8>,
    request: RegionalPredictionRequest,
}

impl Selection {
    pub(super) fn read(&self) -> Result<Configuration> {
        let bytes = read_track_configuration(
            &self.path,
            &self.sha256,
            live::MAX_CONFIG_BYTES,
            "source prediction",
        )?;
        let request = RegionalPredictionRequest::from_bytes(&bytes)?;
        Ok(Configuration { bytes, request })
    }
}

pub(super) type Dispatch = derived::Dispatch<Work>;
pub(super) type Run = derived::Run<Forecasts>;

#[derive(Clone)]
pub(super) enum Work {
    Revisions(Vec<ProductEnvelope>),
    UpstreamClosed,
}

impl derived::Input for Work {
    fn accounted_bytes(&self) -> Result<usize> {
        match self {
            Self::Revisions(revisions) => derived::product_bytes(revisions),
            Self::UpstreamClosed => Ok(0),
        }
    }
}

pub(super) fn offer(
    dispatch: &Dispatch,
    products: &[ProductEnvelope],
    conditional_event_custody: bool,
) {
    let revisions: Vec<_> = products
        .iter()
        .filter(|product| {
            (product.product_kind == ProductKind::SourceRevision
                && product.payload_schema_version != live::SOURCE_MAGNITUDE_SCHEMA)
                || (conditional_event_custody
                    && product.product_kind == ProductKind::EventHypothesis)
        })
        .cloned()
        .collect();
    if revisions
        .iter()
        .any(|item| item.product_kind == ProductKind::SourceRevision)
    {
        dispatch.offer(Work::Revisions(revisions));
    }
}

pub(super) fn upstream_closed(dispatch: &Dispatch) {
    dispatch.offer(Work::UpstreamClosed);
}

#[allow(clippy::too_many_arguments)]
pub(super) fn start(
    root: &Path,
    minimum_free: u64,
    config: Configuration,
    source: &live::Summary,
    started: ClockReading,
    clock: Arc<AuthorityClock>,
    policy: Option<conditional_policy::Parents>,
    show_on_desktop: bool,
) -> Result<(Run, Option<RegionalPredictionReceiver>)> {
    let request_sha256 = hash(&config.bytes);
    let mut original = ImmutableObjectWriter::create(root, CONFIG_NAME)?;
    original.write(&config.bytes)?;
    original.promote()?;
    let mut selection = derived::declaration(JOURNAL_NAME);
    selection["original_request"] = json!(CONFIG_NAME);
    selection["original_request_sha256"] = json!(request_sha256);
    selection["source_configuration_sha256"] = json!(source.configuration_sha256);
    let prediction = config.request.bind(source);
    let (view, receive) = if show_on_desktop {
        let (sender, receiver) = prediction.regional_publication_channel();
        (Some(sender), Some(receiver))
    } else {
        (None, None)
    };
    let engine = Forecasts {
        prediction,
        view,
        request_sha256,
        heads: BTreeMap::new(),
        event_parents: BTreeMap::new(),
        unmatched_event_revisions: 0,
        late_active_revisions: 0,
        late_active_fields: 0,
        policy,
    };
    let run = Run::start(
        root,
        derived::journal_storage(minimum_free, None),
        engine,
        started,
        clock,
        json!({"selection":selection}),
        None,
    )?;
    Ok((run, receive))
}

pub(super) struct Forecasts {
    prediction: RegionalPrediction,
    view: Option<RegionalPredictionSender>,
    request_sha256: String,
    heads: BTreeMap<OpaqueId, ProductEnvelope>,
    event_parents: BTreeMap<OpaqueId, (Revision, Arc<source_event::Emission>)>,
    unmatched_event_revisions: u64,
    late_active_revisions: u64,
    late_active_fields: u64,
    policy: Option<conditional_policy::Parents>,
}

impl derived::Track for Forecasts {
    type Input = Work;
    const NAME: &'static str = "source prediction";
    const UPDATE: &'static str = "native_source_prediction_update";
    const JOURNAL_FILE: &'static str = "regional-source-prediction.jsonl";
    const ADMISSION_CLOCK: &'static str = "source_dispatch_clock";

    fn update(&mut self, work: Option<&Work>, clock: &dyn Clock) -> Result<Vec<ProductEnvelope>> {
        let mut proposed = Vec::new();
        if let Some(Work::Revisions(parents)) = work {
            let mut hypotheses = BTreeMap::new();
            if self.policy.is_some() {
                for hypothesis in parents
                    .iter()
                    .filter(|item| item.product_kind == ProductKind::EventHypothesis)
                {
                    hypotheses
                        .entry((hypothesis.product_id.as_str(), hypothesis.revision))
                        .and_modify(|existing| *existing = None)
                        .or_insert(Some(hypothesis));
                }
            }
            for parent in parents
                .iter()
                .filter(|item| item.product_kind == ProductKind::SourceRevision)
            {
                let current = parent.lifecycle.is_current();
                if !current
                    && !self.heads.values().any(|field| {
                        field.payload["source"]["product_id"] == parent.product_id.as_str()
                    })
                {
                    continue;
                }
                let fields = self.prediction.products(parent, clock)?;
                if fields.is_empty() && current {
                    self.late_active_revisions += 1;
                }
                let event = if current && self.policy.is_some() && !fields.is_empty() {
                    let matched = parent
                        .product_id
                        .as_str()
                        .strip_suffix(".source")
                        .and_then(|stem| {
                            let id = format!("{stem}.hypothesis");
                            hypotheses
                                .get(&(id.as_str(), parent.revision))
                                .copied()
                                .flatten()
                        })
                        .and_then(|hypothesis| {
                            source_event::match_revision(parent, hypothesis)
                                .ok()
                                .map(|identity| {
                                    Arc::new(source_event::Emission {
                                        identity,
                                        source: parent.clone(),
                                        hypothesis: hypothesis.clone(),
                                    })
                                })
                        });
                    self.unmatched_event_revisions += u64::from(matched.is_none());
                    matched
                } else {
                    None
                };
                proposed.extend(fields.into_iter().map(|field| (field, event.clone())));
            }
        }
        let reading = clock.now()?;
        let utc = ProtocolTimestamp::from_utc(reading.utc.utc());
        let lease_elapsed = |field: &ProductEnvelope| {
            Ok::<_, anyhow::Error>(
                prediction::regional_expiry(field)? <= reading.monotonic
                    || field.expiry_utc.is_none_or(|expiry| expiry <= utc),
            )
        };
        let closed = matches!(work, Some(Work::UpstreamClosed));
        let mut output = Vec::new();
        let mut revised = BTreeSet::new();
        for (field, event) in proposed {
            if field.lifecycle.is_current() && lease_elapsed(&field)? {
                self.late_active_fields += 1;
                continue;
            }
            revised.insert(field.product_id.clone());
            self.event_parents.remove(&field.product_id);
            if let Some(event) = event {
                self.event_parents
                    .insert(field.product_id.clone(), (field.revision, event));
            }
            output.push(field);
        }
        let mut expired = Vec::new();
        for field in self.heads.values() {
            if !revised.contains(&field.product_id) && (closed || lease_elapsed(field)?) {
                expired.push(field.clone());
            }
        }
        let reason = if closed {
            "regional forecast upstream ended"
        } else {
            "regional forecast source lease elapsed"
        };
        output.extend(prediction::regional_withdrawals(&expired, reading, reason)?);
        for field in &output {
            if field.lifecycle.is_current() {
                self.heads.insert(field.product_id.clone(), field.clone());
            } else {
                self.heads.remove(&field.product_id);
                self.event_parents.remove(&field.product_id);
            }
        }
        Ok(output)
    }

    fn publication_expiry(
        product: &ProductEnvelope,
        _batch: &[ProductEnvelope],
    ) -> Result<Option<MonotonicTimestamp>> {
        Ok(Some(prediction::regional_expiry(product)?))
    }

    fn admitted_batch(&self, products: &[ProductEnvelope]) {
        if let Some(view) = &self.view
            && let Err(error) = view.offer_admitted(products)
        {
            tracing::debug!(%error, "regional prediction presentation unavailable");
        }
    }

    fn terminal_admitted(&self, products: &[ProductEnvelope]) {
        self.admitted_batch(products);
    }

    fn admitted(&self, heads: &BTreeMap<OpaqueId, ProductEnvelope>) {
        if let Some(policy) = &self.policy {
            policy.forecasts(heads, &self.event_parents);
        }
    }

    fn stopped(&self) {
        if let Some(policy) = &self.policy {
            policy.closed();
        }
    }

    fn withdraw(
        &mut self,
        confirmed: &[ProductEnvelope],
        reading: ClockReading,
        reason: &str,
    ) -> Result<Vec<ProductEnvelope>> {
        Ok(prediction::regional_withdrawals(
            confirmed, reading, reason,
        )?)
    }

    fn summary(&self) -> Value {
        json!({"original_request_sha256":self.request_sha256,
            "late_active_revisions":self.late_active_revisions,
            "late_active_fields":self.late_active_fields,"unmatched_event_revisions":self.unmatched_event_revisions,
            "warning_capability":false})
    }
}
