//! Finite motion grids over revisions admitted by the ordered station journal.

use std::{collections::BTreeMap, path::Path, sync::Arc, time::Duration};

use anyhow::ensure;
use anyhow::{Context, Result};
use eew_backend::{
    BackendError,
    live_station::nowcast::{Publisher, RegionalNowcastSender},
};
use eew_core::{Clock, ClockReading};
use eew_domain::{ContentHash, MonotonicTimestamp};
use eew_protocol::{OpaqueId, ProducerIdentity, ProductEnvelope, ProductKind, Sha256Hex};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{
    AuthorityClock, DirectMotionSelection, JournalStoragePolicy, derived, hash, journal_segments,
    observed_policy,
};

pub(super) const JOURNAL_NAME: &str = "regional-direct-motion.journal";
pub(super) const CONFIG_NAME: &str = "regional-direct-motion-config.json";
pub(super) const PROJECTION_SCHEDULE: &str = "bounded_fifo_collection/1";
pub(super) const PUBLICATION_LEASE_REASON: &str =
    "regional direct-motion publication missed its lease";

pub(super) fn declaration(
    selection: &DirectMotionSelection,
    bytes: &[u8],
    projection_interval: Option<u64>,
    maximum_epochs: Option<u8>,
) -> Value {
    let mut value = derived::declaration(JOURNAL_NAME);
    if let Some(maximum) = maximum_epochs {
        value["journal"] = journal_layout(maximum);
    }
    value["authority"] = json!(selection.authority);
    value["original_config_sha256"] = json!(hash(bytes));
    value["original_config"] = json!(CONFIG_NAME);
    value["maximum_cell_comparisons"] = json!(selection.maximum_cell_comparisons);
    value["comparison_budget_scope"] = json!("per_projection");
    value["input"] = json!("verified station motion admitted to the ordered regional journal");
    if let Some(millis) = projection_interval {
        value["projection_schedule"] = json!(PROJECTION_SCHEDULE);
        value["projection_interval_millis"] = json!(millis);
        value["collecting_batches"] = json!(derived::MAX_PROJECTION_BATCHES);
        value["collecting_payload_bytes_target"] = json!(derived::PROJECTION_TARGET_BYTES);
        value["pending_projections"] = json!(derived::PENDING_PROJECTIONS);
        value["in_flight_batches"] = json!(derived::MAX_PROJECTION_BATCHES);
    }
    value
}

pub(super) fn journal_layout(maximum_epochs: u8) -> Value {
    journal_segments::Encoding::GzipCompactEpoch.segmented_selection(
        JOURNAL_NAME,
        derived::SEGMENT_BYTES,
        Some(maximum_epochs),
    )
}

pub(super) fn journal_epochs(layout: &Value) -> Result<u8> {
    let maximum = u8::try_from(
        layout["maximum_epochs"]
            .as_u64()
            .context("direct-motion journal epoch count")?,
    )?;
    journal_segments::validate_epochs(maximum)?;
    ensure!(
        *layout == journal_layout(maximum),
        "invalid direct-motion journal layout"
    );
    Ok(maximum)
}

pub(super) type Dispatch = derived::Dispatch<Vec<ProductEnvelope>>;
pub(super) type Run = derived::Run<Motion>;

pub(super) fn offer(dispatch: &Dispatch, products: &[ProductEnvelope]) {
    let motion = products
        .iter()
        .filter(|product| product.product_kind == ProductKind::StationGroundMotion);
    if motion.clone().next().is_some() {
        dispatch.offer(motion.cloned().collect());
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn start(
    root: &Path,
    storage: JournalStoragePolicy,
    producer: &ProducerIdentity,
    selection: &DirectMotionSelection,
    bytes: &[u8],
    started: ClockReading,
    motion_config: eew_backend::live_station::nowcast::MotionConfigurations,
    clock: Arc<AuthorityClock>,
    projection_interval: Option<u64>,
    policy: Option<Arc<observed_policy::Inbox>>,
    nowcast_ready: Option<super::station_view::NowcastReady>,
) -> Result<Run> {
    let run_id = ContentHash::from_bytes(
        Sha256::digest(serde_json::to_vec(&(
            "finite-regional-direct-motion/1",
            &selection.authority,
            started,
        ))?)
        .into(),
    );
    let mut header = json!({"selection":declaration(selection, bytes, projection_interval, storage.maximum_epochs)});
    let field = match &motion_config {
        eew_backend::live_station::nowcast::MotionConfigurations::Common(_) => {
            "station_motion_configuration_sha256"
        }
        eew_backend::live_station::nowcast::MotionConfigurations::ByStation(_) => {
            "station_motion_configurations"
        }
    };
    header[field] = json!(motion_config);
    let publisher = Publisher::new_regional_working(
        producer,
        bytes,
        run_id,
        started.utc.utc(),
        motion_config,
        selection.maximum_cell_comparisons,
    )?;
    header["configuration_sha256"] = json!(publisher.summary.configuration_sha256);
    let (view, ready) = if let Some(ready) = nowcast_ready {
        let (sender, receiver) = publisher.regional_publication_channel()?;
        (Some(sender), Some((ready, receiver)))
    } else {
        (None, None)
    };
    let run = Run::start(
        root,
        storage,
        Motion {
            publisher,
            policy,
            view,
            input_cut: None,
            reprojection_at: None,
        },
        started,
        clock,
        header,
        projection_interval.map(Duration::from_millis),
    )?;
    if let Some((ready, receiver)) = ready {
        ready.send(Some(receiver)).unwrap_or(());
    }
    Ok(run)
}

pub(super) struct Motion {
    publisher: Publisher,
    policy: Option<Arc<observed_policy::Inbox>>,
    view: Option<RegionalNowcastSender>,
    input_cut: Option<derived::GridInputCut>,
    reprojection_at: Option<MonotonicTimestamp>,
}

impl Motion {
    fn project(
        &mut self,
        parents: &[ProductEnvelope],
        clock: &dyn Clock,
    ) -> Result<(
        ClockReading,
        Vec<ProductEnvelope>,
        Option<derived::PublicationLeaseMiss>,
    )> {
        self.reprojection_at = None;
        let projection = match self.publisher.update_measured(parents, clock) {
            Ok((checked, products)) => (checked, products, None),
            Err(BackendError::DevelopmentDirectMotionLeaseExpired {
                checked,
                completed,
                expiry,
            }) => (
                checked,
                Vec::new(),
                Some(derived::PublicationLeaseMiss {
                    stage: derived::PublicationLeaseStage::Computation,
                    expiry_monotonic: expiry,
                    observed_at: completed,
                }),
            ),
            Err(error) => return Err(error.into()),
        };
        Ok(projection)
    }
}

impl derived::Input for Vec<ProductEnvelope> {
    fn accounted_bytes(&self) -> Result<usize> {
        derived::product_bytes(self)
    }
}

impl derived::Track for Motion {
    type Input = Vec<ProductEnvelope>;
    const NAME: &'static str = "direct-motion";
    const UPDATE: &'static str = "native_direct_motion_update";
    const JOURNAL_FILE: &'static str = "regional-direct-motion.jsonl";

    fn update(
        &mut self,
        work: Option<&Self::Input>,
        clock: &dyn Clock,
    ) -> Result<Vec<ProductEnvelope>> {
        let (checked, products, lease_miss) =
            self.project(work.map_or(&[], Vec::as_slice), clock)?;
        self.input_cut = None;
        if !products.is_empty() || lease_miss.is_some() {
            self.input_cut = Some(derived::GridInputCut {
                checked,
                combined_sha256: work.map(|parents| batch_digest(parents)).transpose()?,
                batches: Vec::new(),
                lease_miss,
            });
        }
        Ok(products)
    }

    fn update_projection_cut(
        &mut self,
        batches: &mut [derived::Batch<Self::Input>],
        clock: &dyn Clock,
    ) -> Result<Vec<ProductEnvelope>> {
        let mut combined = Vec::new();
        let mut combined_digest = Sha256::new();
        combined_digest.update(b"[");
        let mut originals = Vec::with_capacity(batches.len());
        for batch in batches {
            ensure!(!batch.work.is_empty(), "empty original motion batch");
            let encoded = serde_json::to_vec(&batch.work)?;
            originals.push(derived::ProjectionBatchIdentity {
                offered_at: batch.offered_at,
                sha256: Sha256Hex::from_content_hash(ContentHash::from_bytes(
                    Sha256::digest(&encoded).into(),
                )),
            });
            if !combined.is_empty() {
                combined_digest.update(b",");
            }
            // The interior of a compact JSON array already contains the
            // original envelope bytes and all within-batch separators.
            combined_digest.update(&encoded[1..encoded.len() - 1]);
            combined.append(&mut batch.work);
        }
        combined_digest.update(b"]");
        let combined_sha256 = Sha256Hex::from_content_hash(ContentHash::from_bytes(
            combined_digest.finalize().into(),
        ));
        let (checked, products, lease_miss) = self.project(&combined, clock)?;
        self.input_cut = Some(derived::GridInputCut {
            checked,
            combined_sha256: Some(combined_sha256),
            batches: originals,
            lease_miss,
        });
        Ok(products)
    }

    fn withdraw(
        &mut self,
        confirmed: &[ProductEnvelope],
        reading: ClockReading,
        reason: &str,
    ) -> Result<Vec<ProductEnvelope>> {
        Ok(self
            .publisher
            .withdraw_published(confirmed, reading, reason)?)
    }

    fn grid_input_cut(&self) -> Option<&derived::GridInputCut> {
        self.input_cut.as_ref()
    }

    fn retry_at(&self) -> Option<MonotonicTimestamp> {
        self.reprojection_at
    }

    fn recover_publication_lease(
        &mut self,
        confirmed: &[ProductEnvelope],
        reading: ClockReading,
    ) -> Result<Vec<ProductEnvelope>> {
        let (withdrawals, retry) = self.publisher.recover_regional_publication_lease(
            confirmed,
            reading,
            PUBLICATION_LEASE_REASON,
        )?;
        self.reprojection_at = retry.then_some(reading.monotonic);
        Ok(withdrawals)
    }
    fn admitted(&self, heads: &BTreeMap<OpaqueId, ProductEnvelope>) {
        if let Some(policy) = &self.policy {
            policy.offer(heads.values().cloned().collect());
        }
    }

    fn admitted_batch(&self, products: &[ProductEnvelope]) {
        if let Some(view) = &self.view
            && let Err(error) = view.offer_admitted(&self.publisher, products)
        {
            tracing::debug!(%error, "regional direct-motion presentation unavailable");
        }
    }

    fn terminal_admitted(&self, products: &[ProductEnvelope]) {
        self.admitted_batch(products);
    }

    fn summary(&self) -> Value {
        json!(&self.publisher.summary)
    }
}

fn batch_digest(parents: &[ProductEnvelope]) -> Result<Sha256Hex> {
    let encoded = serde_json::to_vec(parents)?;
    Ok(Sha256Hex::from_content_hash(ContentHash::from_bytes(
        Sha256::digest(encoded).into(),
    )))
}
