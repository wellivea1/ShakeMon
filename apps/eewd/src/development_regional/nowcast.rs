//! Finite motion grids over revisions admitted by the ordered station journal.

use std::{collections::BTreeMap, path::Path, sync::Arc};

use anyhow::Result;
use eew_backend::live_station::nowcast::Publisher;
use eew_core::{Clock, ClockReading};
use eew_domain::ContentHash;
use eew_protocol::{OpaqueId, ProducerIdentity, ProductEnvelope, ProductKind};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{AuthorityClock, DirectMotionSelection, derived, hash};

const JOURNAL_NAME: &str = "regional-direct-motion.journal";
pub(super) const CONFIG_NAME: &str = "regional-direct-motion-config.json";

pub(super) fn declaration(selection: &DirectMotionSelection, bytes: &[u8]) -> Value {
    let mut value = derived::declaration(JOURNAL_NAME);
    value["authority"] = json!(selection.authority);
    value["original_config_sha256"] = json!(hash(bytes));
    value["original_config"] = json!(CONFIG_NAME);
    value["maximum_cell_comparisons"] = json!(selection.maximum_cell_comparisons);
    value["comparison_budget_scope"] = json!("per_projection");
    value["input"] = json!("verified station motion admitted to the ordered regional journal");
    value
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
    minimum_free_bytes: u64,
    producer: &ProducerIdentity,
    selection: &DirectMotionSelection,
    bytes: &[u8],
    started: ClockReading,
    motion_config: eew_backend::live_station::nowcast::MotionConfigurations,
    clock: Arc<AuthorityClock>,
    policy: Option<Dispatch>,
) -> Result<Run> {
    let run_id = ContentHash::from_bytes(
        Sha256::digest(serde_json::to_vec(&(
            "finite-regional-direct-motion/1",
            &selection.authority,
            started,
        ))?)
        .into(),
    );
    let mut header = json!({"selection":declaration(selection, bytes)});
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
    Run::start(
        root,
        minimum_free_bytes,
        Motion {
            publisher,
            policy,
            input_cut: None,
        },
        started,
        clock,
        header,
    )
}

pub(super) struct Motion {
    publisher: Publisher,
    policy: Option<Dispatch>,
    input_cut: Option<(ClockReading, Option<ContentHash>)>,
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
        let (checked, products) = self
            .publisher
            .update_measured(work.map_or(&[], Vec::as_slice), clock)?;
        self.input_cut = None;
        if !products.is_empty() {
            let batch = work
                .map(|parents| -> Result<ContentHash> {
                    let mut digest = Sha256::new();
                    serde_json::to_writer(&mut digest, parents)?;
                    Ok(ContentHash::from_bytes(digest.finalize().into()))
                })
                .transpose()?;
            self.input_cut = Some((checked, batch));
        }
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

    fn grid_input_cut(&self) -> Option<(ClockReading, Option<ContentHash>)> {
        self.input_cut
    }
    fn admitted(&self, heads: &BTreeMap<OpaqueId, ProductEnvelope>) {
        if let Some(policy) = &self.policy {
            policy.offer(heads.values().cloned().collect());
        }
    }
    fn summary(&self) -> Value {
        json!(&self.publisher.summary)
    }
}
