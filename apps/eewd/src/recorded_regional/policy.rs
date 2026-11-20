//! Optional direct-motion site policy at a recorded regional clock cut.

use std::path::PathBuf;

use anyhow::Result;
use eew_backend::site::policy::RecordedObservedPolicy;
use eew_core::ClockReading;
use eew_protocol::{ProducerIdentity, ProductEnvelope};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{RecordOutput, read_track_configuration, timing};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Selection {
    path: PathBuf,
    sha256: String,
    pub(crate) authority: String,
}

impl Selection {
    pub fn read(&self) -> Result<Vec<u8>> {
        read_track_configuration(
            &self.path,
            &self.sha256,
            RecordedObservedPolicy::MAX_CONFIG_BYTES,
            "site policy",
        )
    }
}

pub(super) struct Track {
    policy: RecordedObservedPolicy,
    declaration: Value,
    cuts: u64,
}

impl Track {
    pub fn new(
        producer: ProducerIdentity,
        selection: &Selection,
        bytes: &[u8],
        origin: ClockReading,
    ) -> Result<Self> {
        Ok(Self {
            policy: RecordedObservedPolicy::new(producer, bytes, &selection.authority, origin)?,
            declaration: json!({
                "authority":selection.authority,
                "original_config_sha256":selection.sha256,
            }),
            cuts: 0,
        })
    }

    pub fn declaration(&self) -> &Value {
        &self.declaration
    }

    pub fn summary(&self) -> Value {
        json!({"declaration":self.declaration,"cuts":self.cuts,"warning_capability":false})
    }

    pub fn expiry_due(&self, reading: ClockReading) -> bool {
        self.policy.expiry_due(reading)
    }

    pub fn observe(
        &mut self,
        parents: impl IntoIterator<Item = ProductEnvelope>,
        reading: ClockReading,
        deliveries: u64,
        output: &mut impl RecordOutput,
    ) -> Result<()> {
        let products = self.policy.update(parents, reading)?;
        if products.is_empty() {
            return Ok(());
        }
        timing::mark("policy_product_ready", self.cuts);
        output.record(&json!({
            "record_type":"native_observed_policy_update",
            "processing_clock":reading, "after_delivery_count":deliveries,
            "products":products, "warning_capability":false,
        }))?;
        timing::mark("policy_row_staged", self.cuts);
        self.cuts += 1;
        Ok(())
    }
}
