//! Shared disk layout for the observed policy producer and signed relay.

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub mod recovery;

pub const LEGACY_OBSERVED_POLICY: &str = "eew.development-regional.observed-policy/1";
pub const EPOCHED_OBSERVED_POLICY: &str = "eew.development-regional.observed-policy/2";
pub const MAX_CUTS_PER_EPOCH: u16 = 512;
pub const GRID_INPUT_GAP_TRIGGER: &str = "grid_input_gap";
pub const TERMINAL_PRUNE_TRIGGER: &str = "terminal_prune";
pub const LEDGER_CONTINUATION_TRIGGER: &str = "ledger_continuation";
// Leave one of the registered ledger generations for explicit clock retirement.
pub const MAX_LIVE_LEDGER_GENERATION: u8 = eew_core::MAX_DECISION_LIFECYCLE_JOURNALS - 2;

pub fn decision_ledger_root(publication: &Path, generation: u8) -> PathBuf {
    if generation == 0 {
        publication.join("decisions")
    } else {
        publication.join(format!("decisions-{generation:02}"))
    }
}

pub fn decision_ledger_predecessors(publication: &Path, generation: u8) -> Vec<PathBuf> {
    (0..generation)
        .map(|index| decision_ledger_root(publication, index))
        .collect()
}

/// Position of unavailable policy inputs in the original direct-motion journal.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GridInputGap {
    pub first_grid: u64,
    pub omitted_grids: u64,
}

impl GridInputGap {
    pub fn end(self) -> Result<u64> {
        ensure!(
            self.first_grid > 0 && self.omitted_grids > 0,
            "empty observed-policy grid gap"
        );
        self.first_grid
            .checked_add(self.omitted_grids)
            .ok_or_else(|| anyhow::anyhow!("observed-policy grid gap overflow"))
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PublicationEpochs {
    maximum_epochs: u8,
    cuts_per_epoch: u16,
}

impl PublicationEpochs {
    pub fn validate(self) -> Result<()> {
        ensure!(
            (2..=16).contains(&self.maximum_epochs)
                && (1..=MAX_CUTS_PER_EPOCH).contains(&self.cuts_per_epoch),
            "regional policy publication requires 2..16 epochs of 1..512 cuts each"
        );
        Ok(())
    }

    pub fn maximum_cuts(self) -> u64 {
        u64::from(self.maximum_epochs) * u64::from(self.cuts_per_epoch)
    }

    pub fn maximum_epochs(self) -> u8 {
        self.maximum_epochs
    }

    pub fn epoch_index(self, ordinal: u64) -> u64 {
        (ordinal - 1) / u64::from(self.cuts_per_epoch)
    }

    pub fn epoch_root(root: &Path, index: u64) -> PathBuf {
        root.join(format!("epoch-{index:04}"))
    }

    pub fn cut_root(self, root: &Path, ordinal: u64) -> PathBuf {
        Self::epoch_root(root, self.epoch_index(ordinal))
    }
}

pub fn validate_publication_epochs(schema: &str, epochs: Option<PublicationEpochs>) -> Result<()> {
    ensure!(
        (schema == EPOCHED_OBSERVED_POLICY) == epochs.is_some(),
        "regional policy publication declaration and epoch layout differ"
    );
    if let Some(layout) = epochs {
        layout.validate()?;
    }
    Ok(())
}
