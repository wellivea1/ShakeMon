//! Optional direct-motion site policy at a recorded regional clock cut.

use std::path::PathBuf;

use anyhow::{Result, ensure};
use eew_backend::site::policy::RecordedObservedPolicy;
use eew_core::ClockReading;
use eew_domain::ContentHash;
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
    #[serde(default)]
    clock_basis: ClockBasis,
}

#[derive(Clone, Copy, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
enum ClockBasis {
    #[default]
    Authored,
    OriginalReceipt,
}

/// One stopped run shared by the recorded inputs, loss observations and finish.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) struct OriginalRun {
    pub result_sha256: ContentHash,
    pub started: ClockReading,
    pub completed: ClockReading,
}

impl Selection {
    pub(super) fn uses_original_receipts(&self) -> bool {
        self.clock_basis == ClockBasis::OriginalReceipt
    }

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
    original_clock: Option<(OriginalRun, ClockReading)>,
}

impl Track {
    pub fn new(
        producer: ProducerIdentity,
        selection: &Selection,
        bytes: &[u8],
        origin: ClockReading,
        original_run: Option<OriginalRun>,
    ) -> Result<Self> {
        let mut declaration = json!({
            "authority":selection.authority,
            "original_config_sha256":selection.sha256,
        });
        let policy = if let Some(run) = original_run {
            declaration["clock_basis"] = json!("original_receipt");
            declaration["original_run_result_sha256"] = json!(run.result_sha256.to_hex());
            RecordedObservedPolicy::new_with_original_receipts(
                producer,
                bytes,
                &selection.authority,
                origin,
                run.result_sha256,
            )?
        } else {
            RecordedObservedPolicy::new(producer, bytes, &selection.authority, origin)?
        };
        Ok(Self {
            policy,
            declaration,
            cuts: 0,
            original_clock: original_run.map(|run| (run, run.started)),
        })
    }

    pub(super) fn advance_clock(&mut self, reading: ClockReading) -> Result<()> {
        if let Some((run, last)) = &mut self.original_clock {
            ensure!(
                reading.utc >= last.utc
                    && reading.monotonic >= last.monotonic
                    && reading.utc <= run.completed.utc
                    && reading.monotonic <= run.completed.monotonic,
                "original policy receipt clocks regress or exceed the stopped run"
            );
            *last = reading;
        }
        Ok(())
    }

    pub(super) fn uses_original_receipts(&self) -> bool {
        self.original_clock.is_some()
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
