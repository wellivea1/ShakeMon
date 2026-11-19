//! Read original loss observations from a caller-pinned, closed regional run.

use std::{
    collections::BTreeMap,
    fs::File,
    io::{BufRead, BufReader, Read},
    path::PathBuf,
};

use anyhow::{Context, Result, ensure};
use eew_core::ClockReading;
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::development_regional::{MAX_JOURNAL_BYTES, MAX_JOURNAL_LINE_BYTES, MAX_RESULT_BYTES};

use super::{RecordedRegionalConfig, hash, read_bounded};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Pin {
    result: PathBuf,
    sha256: String,
}

pub(super) struct OriginalLossJournal {
    pub(super) run_sha256: String,
    pub(super) journal_sha256: String,
    result: Value,
    observations: BTreeMap<(String, String), (ClockReading, u64)>,
}

impl OriginalLossJournal {
    pub(super) fn open(pin: Pin, config: &RecordedRegionalConfig) -> Result<Self> {
        let root = pin
            .result
            .parent()
            .context("missing original regional run root")?;
        ensure!(
            pin.result.is_absolute()
                && pin
                    .result
                    .file_name()
                    .is_some_and(|name| name == "result.json")
                && config
                    .connections
                    .iter()
                    .any(|connection| { connection.capture_directory.parent() == Some(root) }),
            "loss journal requires the original stopped result of a captured connection"
        );
        let raw = read_bounded(&pin.result, MAX_RESULT_BYTES)?;
        ensure!(
            hash(&raw) == pin.sha256,
            "original regional result SHA-256 differs"
        );
        let result: Value = serde_json::from_slice(&raw)?;
        ensure!(
            result["status"] == "stopped"
                && result["execution_mode"] == "development_regional_provider"
                && result["warning_capability"] == false
                && result.get("authority_failure").is_some_and(Value::is_null)
                && result["journal"].get("failure").is_some_and(Value::is_null),
            "loss journal requires a closed regional result without authority failure"
        );
        let journal = &result["journal"];
        let started: ClockReading = serde_json::from_value(result["started_at"].clone())?;
        let completed: ClockReading = serde_json::from_value(result["completed_at"].clone())?;
        ensure!(
            started.monotonic <= completed.monotonic,
            "original loss journal run clock regresses"
        );
        let expected_hash = journal["sha256"]
            .as_str()
            .context("missing synced flat journal digest")?;
        let expected_bytes = journal["bytes_written"]
            .as_u64()
            .context("missing journal byte count")?;
        let expected_lines = journal["lines_written"]
            .as_u64()
            .context("missing journal line count")?;
        ensure!(
            expected_bytes <= MAX_JOURNAL_BYTES as u64 && expected_lines >= 2,
            "original loss journal exceeds its bounds or lacks terminal records"
        );
        let mut input =
            BufReader::new(File::open(root.join("regional.jsonl"))?).take(expected_bytes + 1);
        let mut observations = BTreeMap::new();
        let mut line = Vec::new();
        let mut byte_count = 0;
        let mut line_count = 0;
        let mut digest = Sha256::new();
        loop {
            line.clear();
            let size = (&mut input)
                .take((MAX_JOURNAL_LINE_BYTES + 1) as u64)
                .read_until(b'\n', &mut line)?;
            if size == 0 {
                break;
            }
            byte_count += size as u64;
            line_count += 1;
            ensure!(
                size <= MAX_JOURNAL_LINE_BYTES
                    && line.ends_with(b"\n")
                    && line_count <= expected_lines
                    && byte_count <= expected_bytes,
                "original loss journal line or total capacity"
            );
            digest.update(&line);
            let row: Value = serde_json::from_slice(&line)?;
            if line_count == 1 {
                ensure!(
                    row["record_type"] == "header"
                        && row["warning_capability"] == false
                        && row["started_at"] == result["started_at"]
                        && row["descriptor_sha256"] == result["descriptor_sha256"],
                    "original loss journal header differs from regional result"
                );
            } else if line_count == expected_lines {
                ensure!(
                    row["record_type"] == "finalization"
                        && row["warning_capability"] == false
                        && row["completed_at"] == result["completed_at"]
                        && row.get("authority_failure").is_some_and(Value::is_null),
                    "original loss journal has no matching successful finalization"
                );
            } else if row["record_type"] == "capture_event"
                && row["capture_event"]["event"] == "transport_failure"
                && let Some(session) = row["capture_event"]["session_id"].as_str()
            {
                let connection = row["connection"]
                    .as_str()
                    .context("missing loss connection")?;
                ensure!(
                    row["sample_loss"] == "unknown",
                    "invalid original loss observation"
                );
                let reading: ClockReading =
                    serde_json::from_value(row["loss_observed_at"].clone())?;
                ensure!(
                    (started.monotonic..=completed.monotonic).contains(&reading.monotonic),
                    "original loss observation is outside its run clock bounds"
                );
                ensure!(
                    observations
                        .insert(
                            (connection.to_owned(), session.to_owned()),
                            (reading, line_count)
                        )
                        .is_none(),
                    "duplicate original loss observation for one transport session"
                );
            }
        }
        ensure!(
            line_count == expected_lines
                && byte_count == expected_bytes
                && format!("{:x}", digest.finalize()) == expected_hash,
            "original loss journal digest or counts differ"
        );
        Ok(Self {
            run_sha256: pin.sha256,
            journal_sha256: expected_hash.to_owned(),
            result,
            observations,
        })
    }

    pub(super) fn verify_connection(&self, start: &Value, result: &Value) -> Result<()> {
        ensure!(
            start["descriptor_sha256"] == self.result["descriptor_sha256"]
                && start["started_at"] == self.result["started_at"]
                && self.result["connections"]
                    .as_array()
                    .is_some_and(|connections| connections.contains(result)),
            "capture connection does not belong to the pinned loss journal run"
        );
        Ok(())
    }

    pub(super) fn loss(&self, connection: &str, session: &str) -> Option<(ClockReading, u64)> {
        self.observations
            .get(&(connection.to_owned(), session.to_owned()))
            .copied()
    }
}
