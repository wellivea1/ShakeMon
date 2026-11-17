//! Recorded consumer of original station motion and its terminal revisions.

use std::{collections::BTreeMap, path::PathBuf};

use anyhow::{Context, Result, ensure};
use eew_backend::{BackendError, live_station::nowcast};
use eew_core::{ClockReading, ManualClock};
use eew_domain::ContentHash;
use eew_protocol::{OpaqueId, ProducerIdentity, ProductEnvelope};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{RecordOutput, RecordedHost, read_track_configuration};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Selection {
    path: PathBuf,
    sha256: String,
    pub(crate) authority: String,
    pub(crate) maximum_cell_comparisons: u64,
}

impl Selection {
    pub fn read(&self) -> Result<Vec<u8>> {
        ensure!(
            !self.authority.is_empty() && self.authority.len() <= 256,
            "recorded direct motion authority capacity"
        );
        read_track_configuration(
            &self.path,
            &self.sha256,
            nowcast::MAX_CONFIG_BYTES,
            "direct motion",
        )
    }
}

pub(super) struct Track {
    publisher: nowcast::Publisher,
    heads: BTreeMap<OpaqueId, ProductEnvelope>,
    authority: String,
    maximum_cell_comparisons: u64,
    failure: Option<String>,
}

impl Track {
    pub fn new(
        host: &RecordedHost,
        producer: &ProducerIdentity,
        selection: &Selection,
        bytes: &[u8],
        clock: ClockReading,
    ) -> Result<Self> {
        let summaries = host.runtime.summaries();
        let motion_config = &summaries
            .first()
            .and_then(|station| station.motion.as_ref())
            .context("recorded direct motion requires observed station motion")?
            .configuration_sha256;
        ensure!(
            summaries.iter().all(|station| station
                .motion
                .as_ref()
                .is_some_and(|motion| motion.configuration_sha256 == *motion_config)),
            "recorded direct motion requires a common station motion configuration"
        );
        let authority =
            ContentHash::from_bytes(Sha256::digest(selection.authority.as_bytes()).into());
        let publisher = nowcast::Publisher::new_bounded_regional(
            producer,
            bytes,
            authority,
            clock.utc.utc(),
            motion_config,
            selection.maximum_cell_comparisons,
        )?;
        Ok(Self {
            publisher,
            heads: BTreeMap::new(),
            authority: selection.authority.clone(),
            maximum_cell_comparisons: selection.maximum_cell_comparisons,
            failure: None,
        })
    }

    pub fn declaration(&self) -> Value {
        json!({
            "authority":self.authority,"maximum_cell_comparisons":self.maximum_cell_comparisons,
            "original_config_sha256":self.publisher.summary.original_config_sha256,
            "configuration_sha256":self.publisher.summary.configuration_sha256,
        })
    }

    pub fn summary(&self) -> Value {
        json!({
            "declaration":self.declaration(),"processing":self.publisher.summary,
            "failure":self.failure,"warning_capability":false,
        })
    }

    pub fn observe(
        &mut self,
        parents: &[ProductEnvelope],
        reading: ClockReading,
        deliveries: u64,
        output: &mut impl RecordOutput,
    ) -> Result<bool> {
        if self.failure.is_some() {
            return Ok(false);
        }
        let clock = ManualClock::new(reading.utc, reading.monotonic);
        let products = match self.publisher.update(parents, &clock) {
            Ok(products) => products,
            Err(BackendError::DevelopmentDirectMotionCapacity { reason }) => {
                let products = self.withdraw(reading, &reason)?;
                self.failure = Some(reason);
                products
            }
            Err(error) => return Err(error.into()),
        };
        if !products.is_empty() || self.failure.is_some() {
            for product in &products {
                if product.lifecycle.is_current() {
                    self.heads
                        .insert(product.product_id.clone(), product.clone());
                } else {
                    self.heads.remove(&product.product_id);
                }
            }
            self.emit(products, reading, deliveries, output)?;
            return Ok(true);
        }
        Ok(false)
    }

    pub fn current_products(&self) -> impl Iterator<Item = ProductEnvelope> + '_ {
        self.heads.values().cloned()
    }

    pub fn finish(
        &mut self,
        reading: ClockReading,
        deliveries: u64,
        output: &mut impl RecordOutput,
    ) -> Result<()> {
        let products = self.withdraw(reading, "end of recorded input")?;
        if !products.is_empty() {
            self.emit(products, reading, deliveries, output)?;
        }
        Ok(())
    }

    fn withdraw(&mut self, reading: ClockReading, reason: &str) -> Result<Vec<ProductEnvelope>> {
        let confirmed = std::mem::take(&mut self.heads)
            .into_values()
            .collect::<Vec<_>>();
        Ok(self
            .publisher
            .withdraw_published(&confirmed, reading, reason)?)
    }

    fn emit(
        &self,
        products: Vec<ProductEnvelope>,
        reading: ClockReading,
        deliveries: u64,
        output: &mut impl RecordOutput,
    ) -> Result<()> {
        output.record(&json!({
            "record_type":"native_direct_motion_update","processing_clock":reading,
            "after_delivery_count":deliveries,"projection_failure":self.failure,
            "products":products,"warning_capability":false,
        }))
    }
}
