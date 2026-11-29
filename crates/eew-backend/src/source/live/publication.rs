//! In-process desktop relay for the regional source owner's admitted journal cuts.
use std::{
    io::{self, Write},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use eew_core::ClockReading;
use eew_domain::{MonotonicTimestamp, UtcTimestamp};
use eew_products::{
    arrival::{ArrivalField, Phase},
    grid::Grid,
    local_magnitude::{SOURCE_MAGNITUDE_SCHEMA, SourceMagnitudeObservation},
    source::{EventHypothesis, MagnitudeEstimate},
    source_v2::{LiveSourceTiming, SourceRevisionV2},
};
use eew_protocol::store::ProductStore;
use eew_protocol::{
    Lifecycle, LineageKind, ProducerIdentity, ProductEnvelope, ProductKind, Revision,
};
use tokio::sync::mpsc;

use super::{MAX_PRODUCTS, Publisher, error, regional_publication_expiry};
use eew_protocol::Sha256Hex;
use sha2::{Digest, Sha256};

const PENDING_CUTS: usize = 4;
const CUT_BYTES: usize = 4 * 1024 * 1024;
const HYPOTHESIS_SCHEMA: &str = "eew.product.event-hypothesis/1";

/// Single-producer capability for the in-process regional source journal owner.
pub struct RegionalSourceSender {
    tx: mpsc::Sender<Vec<ProductEnvelope>>,
    failed: Arc<AtomicBool>,
}

/// Receiver bound to a regional publisher and its original configuration.
pub struct RegionalSourceReceiver {
    cuts: AdmittedCuts,
    owner: ProducerIdentity,
    magnitude_owner: Option<ProducerIdentity>,
    start: UtcTimestamp,
    evidence_class: String,
    model_id: String,
    grid: Grid,
    pub(crate) withheld: bool,
    pub(crate) next_expiry: Option<MonotonicTimestamp>,
}

impl Publisher {
    /// Select this only for the dispatcher that owns the admitted regional journal.
    /// The sender must see complete journal-admitted cuts in their original order.
    pub fn regional_publication_channel(
        &self,
    ) -> Result<(RegionalSourceSender, RegionalSourceReceiver), crate::BackendError> {
        if self.regional_work.is_none() {
            return Err(error(
                "regional desktop source requires a regional publisher",
            ));
        }
        let (sender, cuts) = admitted_cut_channel();
        let owner = self.state.producer.clone();
        let magnitude_owner = self.state.regional_magnitude.as_ref().map(|_| {
            let mut magnitude = owner.clone();
            magnitude.component = "eew-backend/development-local-magnitude".to_owned();
            magnitude
        });
        Ok((
            sender,
            RegionalSourceReceiver {
                cuts,
                owner,
                magnitude_owner,
                start: self.state.origin,
                evidence_class: self.state.evidence_class.clone(),
                model_id: self.summary.config.source.fitting.model.model_id.clone(),
                grid: self.summary.config.source.fitting.grid.clone(),
                withheld: false,
                next_expiry: None,
            },
        ))
    }
}

impl RegionalSourceSender {
    pub(crate) fn refuse(&self) {
        self.failed.store(true, Ordering::Release);
    }

    /// Offer one exact cut after the authoritative owner admits it to its journal.
    /// The producer never waits on desktop IPC. A missed cut closes the projection.
    pub fn offer_admitted(&self, products: &[ProductEnvelope]) -> Result<(), crate::BackendError> {
        if products.is_empty() {
            return Ok(());
        }
        let offer = (|| {
            if self.failed.load(Ordering::Acquire) || products.len() > MAX_PRODUCTS {
                return Err(error("regional desktop source cut unavailable"));
            }
            let permit = self
                .tx
                .try_reserve()
                .map_err(|_| error("regional desktop source queue unavailable"))?;
            serde_json::to_writer(CutLimit(CUT_BYTES), products)
                .map_err(|_| error("regional desktop source cut exceeds its byte limit"))?;
            permit.send(products.to_vec());
            Ok(())
        })();
        if offer.is_err() {
            self.failed.store(true, Ordering::Release);
        }
        offer
    }
}

/// Bounded ordered delivery shared by the independent regional owners.
pub(crate) struct AdmittedCuts {
    rx: mpsc::Receiver<Vec<ProductEnvelope>>,
    failed: Arc<AtomicBool>,
}

pub(crate) fn admitted_cut_channel() -> (RegionalSourceSender, AdmittedCuts) {
    let (tx, rx) = mpsc::channel(PENDING_CUTS);
    let failed = Arc::new(AtomicBool::new(false));
    (
        RegionalSourceSender {
            tx,
            failed: failed.clone(),
        },
        AdmittedCuts { rx, failed },
    )
}

impl AdmittedCuts {
    pub(crate) fn failed(&self) -> bool {
        self.failed.load(Ordering::Acquire)
    }

    pub(crate) fn closed(&self) -> bool {
        self.rx.is_closed()
    }

    pub(crate) fn next(&mut self) -> Option<Vec<ProductEnvelope>> {
        self.rx.try_recv().ok()
    }

    pub(crate) fn close(&mut self) {
        self.rx.close();
        while self.rx.try_recv().is_ok() {}
    }
}

struct CutLimit(usize);

impl Write for CutLimit {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 = self
            .0
            .checked_sub(bytes.len())
            .ok_or_else(|| io::Error::other("cut byte limit"))?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl RegionalSourceReceiver {
    pub(crate) fn owns(&self, p: &ProductEnvelope) -> bool {
        match (p.product_kind, p.payload_schema_version.as_str()) {
            (ProductKind::EventHypothesis, HYPOTHESIS_SCHEMA)
            | (ProductKind::SourceRevision, SourceRevisionV2::LIVE_SCHEMA)
            | (ProductKind::ArrivalField, ArrivalField::SCHEMA) => p.producer == self.owner,
            (ProductKind::SourceRevision, SOURCE_MAGNITUDE_SCHEMA) => {
                self.magnitude_owner.as_ref() == Some(&p.producer)
            }
            _ => false,
        }
    }

    pub(crate) const fn has_magnitude(&self) -> bool {
        self.magnitude_owner.is_some()
    }

    pub(crate) fn failed(&self) -> bool {
        self.cuts.failed()
    }

    pub(crate) fn closed(&self) -> bool {
        self.cuts.closed()
    }

    pub(crate) fn next(&mut self) -> Option<Vec<ProductEnvelope>> {
        self.cuts.next()
    }

    pub(crate) fn stop(&mut self) {
        self.withheld = true;
        self.cuts.close();
    }

    pub(crate) fn matches_source_configuration(&self, configuration_sha256: &str) -> bool {
        self.owner.configuration_sha256.to_hex() == configuration_sha256
    }

    pub(crate) fn owns_source(&self, source: &ProductEnvelope) -> bool {
        source.payload_schema_version == SourceRevisionV2::LIVE_SCHEMA && self.owns(source)
    }

    /// Verify the original boundary and relations while the store holds the last
    /// committed revision. The publisher already admitted the original station
    /// epochs, full pick/candidate envelopes and waveform witnesses.
    pub(crate) fn validate(
        &self,
        product: &ProductEnvelope,
        batch: &[ProductEnvelope],
        store: &ProductStore,
        now: ClockReading,
    ) -> Result<(), crate::BackendError> {
        product.validate().map_err(error)?;
        if !self.owns(product) || product.lifecycle == Lifecycle::Final {
            return Err(error(
                "regional desktop source producer or lifecycle mismatch",
            ));
        }
        let previous = store.get(&product.product_id);
        if let Some(old) = previous {
            if !self.owns(old) || (old != product && old.revision.next() != Some(product.revision))
            {
                return Err(error("regional desktop source revision discontinuity"));
            }
            if product.lifecycle == Lifecycle::Expired
                && old.lifecycle == Lifecycle::Active
                && old.payload == product.payload
                && old.lineage == product.lineage
                && product.created_utc == product.effective_utc
                && product.expiry_utc == Some(product.created_utc)
                && product.created_utc.utc() <= now.utc.utc()
            {
                // The authoritative dispatcher withholds the retained body on
                // shutdown. A desktop-only withhold uses the same shape.
                return Ok(());
            }
        } else if product.payload_schema_version != SOURCE_MAGNITUDE_SCHEMA
            && product.revision != Revision::FIRST
        {
            return Err(error(
                "regional desktop source history is missing an initial revision",
            ));
        }

        if product.payload_schema_version == SOURCE_MAGNITUDE_SCHEMA {
            return self.validate_magnitude(product, batch);
        }
        let time = self.timing(product)?;
        let remaining =
            i64::try_from(time.expiry_monotonic.nanos() - time.published_monotonic.nanos())
                .map_err(error)?;
        if time.published_monotonic > now.monotonic
            || time.published_utc > now.utc.utc()
            || time.published_utc != product.created_utc.utc()
            || product.created_utc != product.effective_utc
            || product.expiry_utc.map(|t| t.unix_nanos())
                != time.published_utc.unix_nanos().checked_add(remaining)
        {
            return Err(error(
                "regional desktop source original clock or lease mismatch",
            ));
        }
        if product.product_kind != ProductKind::SourceRevision
            && (product.payload["experimental"] != true
                || product.payload["warning_capability"] != false)
        {
            return Err(error("regional desktop source qualification mismatch"));
        }
        match product.product_kind {
            ProductKind::EventHypothesis => {
                let h: EventHypothesis = body(product)?;
                if format!("{}.hypothesis", h.hypothesis_id) != product.product_id.as_str()
                    || h.revisions.len() != 1
                    || u64::from(h.revisions[0]) != product.revision.get()
                    || product.payload["observation_basis"] != "unselected_system_phase_pick"
                    || !product
                        .payload
                        .get("probability")
                        .is_some_and(serde_json::Value::is_null)
                    || !product.payload["input_provenance"].is_array()
                {
                    return Err(error("regional desktop source hypothesis basis mismatch"));
                }
            }
            ProductKind::SourceRevision => {
                let source: SourceRevisionV2 = body(product)?;
                source.validate().map_err(error)?;
                let stem = source
                    .product_id
                    .strip_suffix(".source")
                    .ok_or_else(|| error("regional source id"))?;
                let h = batch
                    .iter()
                    .find(|h| {
                        self.owns(h)
                            && h.product_kind == ProductKind::EventHypothesis
                            && h.product_id.as_str() == format!("{stem}.hypothesis")
                            && h.revision == product.revision
                            && h.lifecycle == product.lifecycle
                            && h.created_utc == product.created_utc
                            && h.expiry_utc == product.expiry_utc
                    })
                    .ok_or_else(|| error("regional source revision has no matched hypothesis"))?;
                if source.product_id != product.product_id.as_str()
                    || u64::from(source.revision) != product.revision.get()
                    || source.evidence_class != self.evidence_class
                    || source.horizontal_uncertainty_km.is_some()
                    || source.depth_uncertainty_km.is_some()
                    || source.origin_time.earliest_s.is_some()
                    || source.origin_time.latest_s.is_some()
                    || h.payload["assigned_pick_ids"]
                        != serde_json::to_value(&source.input_observation_ids).map_err(error)?
                    || !source.model_hashes.iter().any(|(id, hash)| {
                        id == "development-consumed-config/1"
                            && *hash == self.owner.configuration_sha256.to_hex()
                    })
                {
                    return Err(error(
                        "regional desktop source identity, inputs or qualification mismatch",
                    ));
                }
                if !matches!(source.magnitude, MagnitudeEstimate::Unavailable)
                    && (!matches!(
                        source.magnitude,
                        MagnitudeEstimate::ProvisionalUncalibrated { .. }
                    ) || !batch.iter().any(|p| {
                        self.owns(p)
                            && p.payload_schema_version == SOURCE_MAGNITUDE_SCHEMA
                            && p.product_id.as_str() == format!("{}.magnitude", source.product_id)
                            && p.revision == product.revision
                    }))
                {
                    return Err(error("regional desktop source magnitude companion absent"));
                }
            }
            ProductKind::ArrivalField => {
                let field: ArrivalField = body(product)?;
                field.validate().map_err(error)?;
                if field.schema_version != ArrivalField::SCHEMA
                    || field.product_id != product.product_id.as_str()
                    || field.velocity_model_id != self.model_id
                    || field.grid != self.grid
                    || field.evidence_class != self.evidence_class
                {
                    return Err(error(
                        "regional desktop source arrival model or identity mismatch",
                    ));
                }
            }
            _ => return Err(error("unsupported regional source product")),
        }
        Ok(())
    }

    fn validate_magnitude(
        &self,
        product: &ProductEnvelope,
        batch: &[ProductEnvelope],
    ) -> Result<(), crate::BackendError> {
        let magnitude: SourceMagnitudeObservation = body(product)?;
        magnitude.validate().map_err(error)?;
        let parent = batch
            .iter()
            .find(|p| {
                self.owns(p)
                    && p.payload_schema_version == SourceRevisionV2::LIVE_SCHEMA
                    && p.product_id.as_str() == magnitude.source_product_id
                    && p.revision == product.revision
                    && p.lifecycle == product.lifecycle
            })
            .ok_or_else(|| error("regional desktop magnitude has no matched original source"))?;
        let source: SourceRevisionV2 = body(parent)?;
        regional_publication_expiry(product, batch)?;
        let hash = Sha256Hex::parse(&format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&parent.payload).map_err(error)?)
        ))
        .map_err(error)?;
        if product.product_id.as_str() != magnitude.product_id
            || magnitude.product_id != format!("{}.magnitude", source.product_id)
            || magnitude.source_revision != source.revision
            || magnitude.estimate != source.magnitude
            || magnitude.source_hypocenter.as_ref() != source.geometry.hypocenter()
            || magnitude.available_at_unix_nanos != product.created_utc.unix_nanos()
            || product.lineage.first().is_none_or(|pin| {
                pin.kind != LineageKind::Product
                    || pin.id.as_str() != format!("{}:{}", source.product_id, source.revision)
                    || pin.sha256 != Some(hash)
            })
        {
            return Err(error("regional desktop magnitude source pin mismatch"));
        }
        Ok(())
    }

    /// Verify every active family against the complete prospective desktop cut.
    pub(crate) fn active_leases(
        &self,
        store: &ProductStore,
    ) -> Result<Vec<MonotonicTimestamp>, crate::BackendError> {
        let heads = store.current_products();
        let regional: Vec<_> = heads.into_iter().filter(|p| self.owns(p)).collect();
        let mut leases = Vec::with_capacity(regional.len());
        for p in &regional {
            if p.payload_schema_version == SOURCE_MAGNITUDE_SCHEMA {
                // The magnitude was admitted with its exact original source.
                let m: SourceMagnitudeObservation = body(p)?;
                let parent = regional
                    .iter()
                    .find(|s| {
                        s.payload_schema_version == SourceRevisionV2::LIVE_SCHEMA
                            && s.product_id.as_str() == m.source_product_id
                            && s.revision == p.revision
                    })
                    .ok_or_else(|| {
                        error("regional desktop magnitude is detached from its source")
                    })?;
                leases.push(self.timing(parent)?.expiry_monotonic);
                continue;
            }
            let expiry = self.timing(p)?.expiry_monotonic;
            if p.product_kind == ProductKind::EventHypothesis {
                let h: EventHypothesis = body(p)?;
                let id = format!("{}.source", h.hypothesis_id);
                if !regional.iter().any(|s| {
                    s.payload_schema_version == SourceRevisionV2::LIVE_SCHEMA
                        && s.product_id.as_str() == id
                        && s.revision == p.revision
                }) {
                    return Err(error(
                        "regional desktop hypothesis is detached from its source",
                    ));
                }
            }
            if p.payload_schema_version == SourceRevisionV2::LIVE_SCHEMA {
                let s: SourceRevisionV2 = body(p)?;
                let id = format!(
                    "{}.hypothesis",
                    s.product_id
                        .strip_suffix(".source")
                        .ok_or_else(|| error("regional source id"))?
                );
                if !regional
                    .iter()
                    .any(|h| h.product_id.as_str() == id && h.revision == p.revision)
                {
                    return Err(error(
                        "regional desktop source is detached from its hypothesis",
                    ));
                }
                if s.geometry.hypocenter().is_some() {
                    let source_ref = format!("{}:{}", s.product_id, s.revision);
                    for phase in [Phase::P, Phase::S] {
                        if regional
                            .iter()
                            .filter(|field| {
                                field.product_kind == ProductKind::ArrivalField
                                    && field.payload["source_revision_id"] == source_ref
                                    && field.payload["phase"]
                                        == serde_json::to_value(phase).unwrap_or_default()
                            })
                            .count()
                            != 1
                        {
                            return Err(error(
                                "regional desktop source requires its matched P and S arrival fields",
                            ));
                        }
                    }
                }
            }
            if p.product_kind == ProductKind::ArrivalField {
                let field: ArrivalField = body(p)?;
                let parent = regional
                    .iter()
                    .find(|s| {
                        s.payload_schema_version == SourceRevisionV2::LIVE_SCHEMA
                            && format!("{}:{}", s.product_id, s.revision.get())
                                == field.source_revision_id
                    })
                    .ok_or_else(|| error("regional desktop arrival is detached from its source"))?;
                let source: SourceRevisionV2 = body(parent)?;
                if source.geometry.hypocenter().is_none()
                    || expiry > self.timing(parent)?.expiry_monotonic
                    || p.lineage.first().is_none_or(|pin| {
                        pin.kind != LineageKind::Product
                            || pin.id.as_str() != field.source_revision_id
                    })
                {
                    return Err(error(
                        "regional desktop arrival original source or lease mismatch",
                    ));
                }
            }
            leases.push(expiry);
        }
        Ok(leases)
    }

    fn timing(&self, product: &ProductEnvelope) -> Result<LiveSourceTiming, crate::BackendError> {
        let timing: LiveSourceTiming =
            serde_json::from_value(product.payload["live_timing"].clone()).map_err(error)?;
        timing.validate().map_err(error)?;
        if timing.session_start_utc != self.start {
            return Err(error("regional desktop source session clock changed"));
        }
        Ok(timing)
    }
}

fn body<T: serde::de::DeserializeOwned>(p: &ProductEnvelope) -> Result<T, crate::BackendError> {
    serde_json::from_value(p.payload.clone()).map_err(error)
}
