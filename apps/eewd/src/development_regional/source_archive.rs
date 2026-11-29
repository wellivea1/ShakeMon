//! Read one original publication from a sealed regional source journal.

use std::{collections::BTreeSet, path::Path};

use anyhow::{Context, Result, ensure};
use eew_core::ClockReading;
use eew_domain::{ContentHash, MonotonicTimestamp};
use eew_protocol::{ProductEnvelope, ProductKind};
use serde_json::{Value, json};

use super::{
    JournalSummary, MAX_DESCRIPTOR_BYTES, MAX_RESULT_BYTES, derived, hash, journal_segments,
    read_bounded, source,
};

/// Select an original source-journal publication by its processing monotonic clock.
/// A clock shared by several rows requires the original zero-based journal ordinal.
/// No row is returned until all segments and the independent finalization pin pass.
///
/// # Errors
/// Returns an error for incomplete custody, mismatched pins, invalid original
/// clocks or envelopes, or a missing or ambiguous cut selection.
pub fn inspect_regional_event_archive(
    result_path: &Path,
    expected_result: ContentHash,
    expected_terminal: ContentHash,
    processing_monotonic: MonotonicTimestamp,
    ordinal: Option<u64>,
) -> Result<Value> {
    let bytes = read_bounded(result_path, MAX_RESULT_BYTES)?;
    ensure!(
        hash(&bytes) == expected_result.to_hex(),
        "regional event archive result SHA-256 mismatch"
    );
    let result: Value = serde_json::from_slice(&bytes)?;
    ensure!(
        matches!(
            result["schema_version"].as_str(),
            Some(
                "eew.development-regional.result/2"
                    | "eew.development-regional.result/3"
                    | "eew.development-regional.result/4"
                    | "eew.development-regional.result/5"
            )
        ) && result["status"] == "stopped"
            && result["warning_capability"] == false
            && result["data_age_qualified"] == false
            && result["receipt_clock_quality"] == "unqualified_host_utc"
            && result.get("authority_failure").is_some_and(Value::is_null)
            && result["journal"].get("failure").is_some_and(Value::is_null),
        "expected a stopped experimental regional result with closed authority"
    );
    let track = &result["verified_source"];
    ensure!(
        track["journal_terminal_state"] == "closed"
            && track.get("failure").is_some_and(Value::is_null)
            && track["warning_capability"] == false
            && track["terminal_generated"] == true
            && track["refused_batches"] == 0
            && track["unprocessed_accepted_batches"] == 0
            && track["processed_batches"].is_u64()
            && track["processed_batches"] == track["accepted_batches"],
        "regional event archive requires a closed, accounted source track"
    );
    let root = result_path
        .parent()
        .context("regional event archive directory")?;
    let source_selection = read_source_selection(root, &result)?;
    let started: ClockReading = serde_json::from_value(result["started_at"].clone())?;
    let journal: JournalSummary = serde_json::from_value(track["journal"].clone())?;

    let mut matched = CutSelection::new(started, processing_monotonic, ordinal);
    let terminal = journal_segments::read_closed_pinned(
        &root.join(source::JOURNAL_NAME),
        &journal,
        derived::SEGMENT_BYTES,
        journal_segments::Encoding::Jsonl,
        None,
        Some(expected_terminal),
        |row| {
            if matched.next_ordinal == 0 {
                validate_header(&row, &result["started_at"], &source_selection)?;
                matched.next_ordinal = 1;
                return Ok(());
            }
            matched.observe(row, false)
        },
    )?;
    ensure!(
        matched.next_ordinal > 0
            && terminal["projection"]["failure"].is_null()
            && terminal["projection"]["processing"] == track["processing"]
            && terminal["projection"]["journal_admitted_products"]
                == track["journal_admitted_products"],
        "regional event archive finalization differs from its pinned result"
    );
    matched.observe(terminal, true)?;
    let (journal_ordinal, cut) = matched.finish()?;
    Ok(json!({
        "regional_result_sha256": expected_result.to_hex(),
        "source_finalization_sha256": expected_terminal.to_hex(),
        "journal_ordinal": journal_ordinal,
        "recorded_source_cut": cut,
        "regional_run_started_at": result["started_at"],
        "regional_run_completed_at": result["completed_at"],
        "source_clock_scope": "original journal admission and processing; host UTC unqualified",
        "warning_capability": false,
    }))
}

fn read_source_selection(root: &Path, result: &Value) -> Result<Value> {
    let descriptor = read_bounded(&root.join("regional-config.json"), MAX_DESCRIPTOR_BYTES)?;
    ensure!(
        result["descriptor_sha256"] == hash(&descriptor),
        "regional event archive descriptor SHA-256 mismatch"
    );
    let descriptor: Value = serde_json::from_slice(&descriptor)?;
    let selection = &descriptor["verified_source"];
    let config_sha256 = selection["sha256"]
        .as_str()
        .context("missing original source config pin")?;
    let config = read_bounded(
        &root.join(source::CONFIG_NAME),
        eew_backend::source::live::MAX_CONFIG_BYTES,
    )?;
    ensure!(
        hash(&config) == config_sha256,
        "regional event archive original source configuration SHA-256 mismatch"
    );
    Ok(selection.clone())
}

fn validate_header(row: &Value, started: &Value, selection: &Value) -> Result<()> {
    let declared = &row["selection"];
    ensure!(
        row["record_type"] == "header"
            && row["started_at"] == *started
            && row["warning_capability"] == false
            && row["data_age_qualified"] == false
            && declared["original_config"] == source::CONFIG_NAME
            && declared["original_config_sha256"] == selection["sha256"]
            && declared["authority"] == selection["authority"]
            && declared["journal"]
                == journal_segments::selection(source::JOURNAL_NAME, derived::SEGMENT_BYTES),
        "regional event archive source header differs from the original selection"
    );
    Ok(())
}

struct CutSelection {
    next_ordinal: u64,
    last_processing: MonotonicTimestamp,
    requested: MonotonicTimestamp,
    ordinal: Option<u64>,
    selected: Option<(u64, Value)>,
    ambiguous: Option<u64>,
    admitted_products: u64,
}

impl CutSelection {
    const fn new(
        started: ClockReading,
        requested: MonotonicTimestamp,
        ordinal: Option<u64>,
    ) -> Self {
        Self {
            next_ordinal: 0,
            last_processing: started.monotonic,
            requested,
            ordinal,
            selected: None,
            ambiguous: None,
            admitted_products: 0,
        }
    }

    fn observe(&mut self, row: Value, terminal: bool) -> Result<()> {
        ensure!(
            row["record_type"]
                == if terminal {
                    "finalization"
                } else {
                    "native_source_update"
                }
                && row["warning_capability"] == false,
            "unexpected regional event archive source row"
        );
        let processing: ClockReading = serde_json::from_value(row["processing_clock"].clone())?;
        let admission: Option<ClockReading> =
            serde_json::from_value(row["station_admission_clock"].clone())?;
        ensure!(
            processing.monotonic >= self.last_processing
                && admission.is_none_or(|admission| admission.monotonic <= processing.monotonic),
            "regional event archive source clocks are out of order"
        );
        self.last_processing = processing.monotonic;

        let products: Vec<ProductEnvelope> = serde_json::from_value(row["products"].clone())?;
        let mut seen = BTreeSet::new();
        for product in &products {
            product.validate()?;
            ensure!(
                matches!(
                    product.product_kind,
                    ProductKind::EventHypothesis
                        | ProductKind::SourceRevision
                        | ProductKind::ArrivalField
                ) && seen.insert(&product.product_id)
                    && (!terminal || !product.lifecycle.is_current()),
                "unexpected or ambiguous regional event archive source product"
            );
        }
        if !terminal {
            self.admitted_products += u64::try_from(products.len())?;
        } else {
            ensure!(
                row["projection"]["journal_admitted_products"] == self.admitted_products,
                "regional event archive product count differs from finalization"
            );
        }

        let ordinal = self.next_ordinal;
        self.next_ordinal += 1;
        if processing.monotonic == self.requested
            && self.ordinal.is_none_or(|selected| selected == ordinal)
        {
            if self.selected.is_none() {
                self.selected = Some((ordinal, row));
            } else {
                self.ambiguous.get_or_insert(ordinal);
            }
        }
        Ok(())
    }

    fn finish(self) -> Result<(u64, Value)> {
        let selection = self.selected.context(
            "no original regional source cut at the requested processing clock and ordinal",
        )?;
        if let Some(other) = self.ambiguous {
            anyhow::bail!(
                "several original source cuts share this processing clock (including ordinals {} and {other}); specify --regional-event-archive-ordinal",
                selection.0
            );
        }
        Ok(selection)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(processing: u64, admission: u64) -> Value {
        json!({
            "record_type":"native_source_update", "warning_capability":false,
            "processing_clock":{"monotonic": processing, "utc": 1_484_006_400_000_000_000_i64},
            "station_admission_clock":{"monotonic": admission, "utc": 1_484_006_400_000_000_000_i64},
            "products":[],
        })
    }

    #[test]
    fn repeated_clocks_require_the_original_ordinal_and_do_not_change_the_cut() -> Result<()> {
        let started = serde_json::from_value(row(0, 0)["processing_clock"].clone())?;
        let requested = MonotonicTimestamp::from_nanos(10);
        let first = row(10, 7);
        let second = row(10, 8);
        let mut ambiguous = CutSelection::new(started, requested, None);
        ambiguous.observe(first.clone(), false)?;
        ambiguous.observe(second.clone(), false)?;
        let Err(refusal) = ambiguous.finish() else {
            anyhow::bail!("ambiguous cut accepted")
        };
        assert!(refusal.to_string().contains("ordinals 0 and 1"));

        let mut exact = CutSelection::new(started, requested, Some(1));
        exact.observe(first, false)?;
        exact.observe(second.clone(), false)?;
        assert_eq!(exact.finish()?, (1, second));

        let mut regressed = CutSelection::new(started, requested, Some(1));
        regressed.observe(row(10, 10), false)?;
        assert!(regressed.observe(row(9, 8), false).is_err());
        assert!(regressed.observe(row(11, 12), false).is_err());
        Ok(())
    }
}
