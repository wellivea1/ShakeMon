//! Read-only support view of finite development capture diagnostics.

use std::{collections::BTreeSet, path::Path};

use anyhow::{Context, Result, ensure};
use eew_core::{ClockReading, DevelopmentCaptureObservations, DevelopmentStreamAdmission};
use eew_domain::{EndpointId, ProviderId, TransportSessionId};
use eew_ingest::WaveformSourceIdentity;
use eew_protocol::Sha256Hex;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{CommandStatus, read_bounded_file, write_output};

const MAX_DIAGNOSTIC_BYTES: usize = 64 * 1024;

#[derive(Deserialize)]
struct Start {
    schema_version: String,
    execution_mode: String,
    started_at: ClockReading,
    provider_id: String,
    endpoint_id: String,
    source_terms_id: String,
    rights_reference: String,
    retention_days: u16,
    public_redistribution_authorized: bool,
}

#[derive(Deserialize)]
struct Finalized {
    schema_version: String,
    execution_mode: String,
    status: String,
    started_at: ClockReading,
    receipt_clock_quality: String,
    data_age_qualified: bool,
    complete_exposure: bool,
    observations: DevelopmentCaptureObservations,
    unresolved_complete_frames: u64,
    read_back_verified_records: Option<usize>,
    failure_category: Option<String>,
    stream_admission: Option<DevelopmentStreamAdmission>,
}

pub(super) fn run(json: bool, root: &Path) -> Result<CommandStatus> {
    let start = read_bounded_file(
        &root.join("start.json"),
        MAX_DIAGNOSTIC_BYTES,
        "development capture start",
    )?;
    let finalized = read_bounded_file(
        &root.join("result.json"),
        MAX_DIAGNOSTIC_BYTES,
        "finalized development capture result",
    )?;
    let view = inspect(&start, &finalized)?;
    write_output(json, &view, || {
        let mut text = format!(
            "Development capture {} · provider {} · {} transport failure(s)",
            view["run"]["status"].as_str().unwrap_or_default(),
            view["provenance"]["provider_id"]
                .as_str()
                .unwrap_or_default(),
            view["run"]["observations"]["transport_failures"]
                .as_u64()
                .unwrap_or_default(),
        );
        if let Some(category) = view["run"]["failure_category"].as_str() {
            text.push_str(&format!("\nRun failure · {category}"));
        }
        if let Some(rows) = view["streams"].as_array() {
            for row in rows {
                text.push_str(&format!(
                    "\n{} · {} · {} admitted, {} unavailable",
                    row["evidence"]["canonical_source"]
                        .as_str()
                        .unwrap_or_default(),
                    row["waveform_admission"].as_str().unwrap_or_default(),
                    row["evidence"]["admitted_waveform_frames"]
                        .as_u64()
                        .unwrap_or_default(),
                    row["evidence"]["unavailable_waveform_frames"]
                        .as_u64()
                        .unwrap_or_default(),
                ));
            }
        } else {
            text.push_str("\nPer-stream admission evidence unavailable in the retained result.");
        }
        text.push_str("\nNormalization, scientific support, data-age qualification and rights review are unavailable from these diagnostics.");
        text
    })?;
    Ok(CommandStatus::Success)
}

fn inspect(start_bytes: &[u8], result_bytes: &[u8]) -> Result<Value> {
    let start: Start = decode(start_bytes, "development capture start")?;
    let result: Finalized = decode(result_bytes, "finalized development capture result")?;
    ensure!(
        start.schema_version == "eew.development-capture.start/1"
            && result.schema_version == "eew.development-capture.result/1"
            && start.execution_mode == "development_provider"
            && result.execution_mode == start.execution_mode
            && result.started_at == start.started_at,
        "development capture start and result have different identities or unsupported formats"
    );
    ensure!(
        result.receipt_clock_quality == "unqualified_host_utc"
            && !result.data_age_qualified
            && !result.complete_exposure
            && !start.public_redistribution_authorized
            && matches!(
                (result.status.as_str(), result.failure_category.is_some()),
                ("stopped", false) | ("failed", true)
            ),
        "unsupported development capture diagnostic state"
    );
    if let Some(category) = &result.failure_category {
        ensure!(
            matches!(
                category.as_str(),
                "receipt_clock"
                    | "run_safety_preflight"
                    | "persistence_deadline"
                    | "acquisition"
                    | "pipeline_shutdown"
                    | "capture_reconciliation"
                    | "read_back"
                    | "unresolved_complete_frames"
                    | "completion_clock"
            ),
            "unsupported development capture failure category"
        );
    }
    let provider = ProviderId::new(start.provider_id)?;
    let endpoint = EndpointId::new(start.endpoint_id)?;
    let rows = result
        .stream_admission
        .as_ref()
        .map(|admission| inspect_streams(admission, result.observations.captured_frames))
        .transpose()?;
    let without_channel = result.stream_admission.as_ref().map(|admission| {
        json!({
            "undecodable_source_frames": admission.undecodable_source_frames,
            "unrouted_capture_frames": admission.unrouted_capture_frames,
            "outside_configured_stream_frames": admission.outside_configured_stream_frames,
        })
    });
    Ok(json!({
        "schema_version": "eewctl.provider.stream-support/1",
        "stream_evidence": if rows.is_some() { "observed_by_capture_owner" } else { "unavailable_in_finalized_result" },
        "provenance": {
            "provider_id": provider, "endpoint_id": endpoint,
            "start_sha256": format!("{:x}", Sha256::digest(start_bytes)),
            "result_sha256": format!("{:x}", Sha256::digest(result_bytes)),
            "execution_mode": result.execution_mode,
            "artifact_basis": "bounded_local_start_and_result_diagnostics",
        },
        "run": {
            "status": result.status, "failure_category": result.failure_category,
            "observations": result.observations, "unresolved_complete_frames": result.unresolved_complete_frames,
            "read_back_verified_records": result.read_back_verified_records,
            "receipt_clock_quality": result.receipt_clock_quality, "data_age_qualified": result.data_age_qualified,
            "complete_exposure": result.complete_exposure,
        },
        "declared_data_use": {
            "terms_reference_recorded": !start.source_terms_id.trim().is_empty(),
            "rights_reference_recorded": !start.rights_reference.trim().is_empty(),
            "operator_retention_days": start.retention_days,
            "public_redistribution_authorized": start.public_redistribution_authorized,
            "independent_rights_review": "unavailable_from_capture_diagnostics",
        },
        "streams": rows,
        "without_configured_stream_attribution": without_channel,
        "scope_limits": {
            "normalization": "unavailable_from_raw_capture_result",
            "scientific_support": "unavailable_from_raw_capture_result",
            "fixture_or_natural_reference_evidence": "unavailable_from_raw_capture_result",
            "transport_failure_attribution": "run_level_only",
            "warning_capability": false,
        },
    }))
}

fn decode<T: serde::de::DeserializeOwned>(bytes: &[u8], kind: &str) -> Result<T> {
    serde_json::from_slice(bytes).map_err(|error| {
        anyhow::anyhow!(
            "invalid {kind} at line {}, column {}",
            error.line(),
            error.column()
        )
    })
}

fn inspect_streams(admission: &DevelopmentStreamAdmission, captured: u64) -> Result<Vec<Value>> {
    ensure!(
        (1..=3).contains(&admission.streams.len()),
        "development stream diagnostics exceed the exact selector count"
    );
    let mut sources = BTreeSet::new();
    let mut total = 0_u64;
    let mut rows = Vec::new();
    for row in &admission.streams {
        let source = WaveformSourceIdentity::from_fdsn_source_id(&row.canonical_source)
            .map_err(|_| anyhow::anyhow!("invalid configured FDSN source in stream evidence"))?;
        ensure!(
            source.source().canonical() == row.canonical_source
                && sources.insert(&row.canonical_source),
            "invalid duplicate or noncanonical configured source"
        );
        ensure!(
            (7..=8).contains(&row.configured_selector.len())
                && row.configured_selector.ends_with(".D")
                && row
                    .configured_selector
                    .bytes()
                    .all(|value| value.is_ascii_uppercase()
                        || value.is_ascii_digit()
                        || matches!(value, b'_' | b'.')),
            "invalid selector in development stream evidence"
        );
        ensure!(
            row.last_admitted.is_some() == (row.admitted_waveform_frames != 0),
            "inconsistent admitted frame witness"
        );
        if let Some(witness) = &row.last_admitted {
            Sha256Hex::parse(&witness.capture_record_id).map_err(anyhow::Error::msg)?;
            Sha256Hex::parse(&witness.payload_sha256).map_err(anyhow::Error::msg)?;
            TransportSessionId::new(&witness.transport_session_id)?;
        }
        total = total
            .checked_add(row.admitted_waveform_frames)
            .and_then(|n| n.checked_add(row.unavailable_waveform_frames))
            .context("stream observation count overflow")?;
        let state = match (
            row.admitted_waveform_frames != 0,
            row.unavailable_waveform_frames != 0,
        ) {
            (false, false) => "unobserved",
            (true, false) => "admitted",
            (false, true) => "unavailable",
            (true, true) => "mixed",
        };
        rows.push(json!({"waveform_admission": state, "evidence": row}));
    }
    let total = total
        .checked_add(admission.undecodable_source_frames)
        .and_then(|n| n.checked_add(admission.unrouted_capture_frames))
        .and_then(|n| n.checked_add(admission.outside_configured_stream_frames));
    ensure!(
        total == Some(captured),
        "per-stream and unattributed counts do not match durable capture observations"
    );
    Ok(rows)
}
