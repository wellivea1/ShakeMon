//! Development-only composition of the existing qualified-count production path.

use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fs,
    io::{self, Write},
    path::PathBuf,
};

use eew_core::{QUALIFIED_COUNT_ANCHOR_IDENTITY, QualifiedCountInitialization};
use serde::Serialize;
use serde_json::{Value, json};

use super::super::{
    load_development_configuration,
    observed_profile_qualified_reference::{
        DEVELOPMENT_PROFILE_97, build_plan_rows, inspect_development_configuration,
        summarize_plan_rows,
    },
    qualified_count_plan::RECORD_ROWS_HASH_DOMAIN,
};
use super::{
    EVIDENCE_CLASS, EXP0018_MAX_PRODUCTION_BYTES, Exp0018AdmittedStream, Exp0018CandidateStream,
    Exp0018ProductionBundle, RecordPlanRow, domain_hash, find_repository_root,
    prepare_exp0017_inputs, process_qualified_count_prepared_scoped, read_bounded_file,
    refuse_file_in_git_worktree, sha256_hex, verify_event_rich_receipt, write_exp0018_bundle,
};

#[path = "candidate_development.rs"]
mod candidates;

pub(super) fn export(arguments: impl Iterator<Item = String>) -> Result<(), Box<dyn Error>> {
    run(arguments, false)
}

pub(super) fn export_candidates(
    arguments: impl Iterator<Item = String>,
) -> Result<(), Box<dyn Error>> {
    run(arguments, true)
}

fn run(arguments: impl Iterator<Item = String>, candidate_run: bool) -> Result<(), Box<dyn Error>> {
    let fields = arguments.collect::<Vec<_>>();
    if !(7..=8).contains(&fields.len()) {
        return Err(concat!(
            "usage: gate_a_coverage event-rich-qualified-count-development-export ",
            "<object-root> <receipt-json> <configuration-json> <configuration-sha256> ",
            "<development-request-json> <development-request-sha256> <new-output-directory> ",
            "[first_sample_anchor|zero_state]"
        )
        .into());
    }
    let initialization = match fields.get(7).map_or("first_sample_anchor", String::as_str) {
        "first_sample_anchor" => QualifiedCountInitialization::FirstSampleAnchor,
        "zero_state" => QualifiedCountInitialization::ZeroState,
        _ => {
            return Err(
                "development initialization must be first_sample_anchor or zero_state".into(),
            );
        }
    };
    let anchored = !initialization.is_zero_state();
    if candidate_run && !anchored {
        return Err("candidate development requires the Gate A first-sample-anchor scope".into());
    }
    let root = PathBuf::from(&fields[0]).canonicalize()?;
    if !root.is_dir() || find_repository_root(&root).is_some() {
        return Err("development inputs must be an outside-Git directory".into());
    }
    let output = PathBuf::from(&fields[6]);
    let parent = output.parent().ok_or("development output has no parent")?;
    if !output.is_absolute()
        || output.exists()
        || !parent.is_dir()
        || fs::symlink_metadata(parent)?.file_type().is_symlink()
    {
        return Err("development output must be new under an existing absolute parent".into());
    }
    refuse_file_in_git_worktree(&output, "development output")?;
    let (configuration, configuration_sha256) =
        load_development_configuration(&PathBuf::from(&fields[2]), &fields[3])?;
    let request_bytes =
        read_bounded_file(&PathBuf::from(&fields[4]), 1_048_576, "development request")?;
    if sha256_hex(&request_bytes) != fields[5] {
        return Err("development request hash disagrees".into());
    }
    let request: Value = serde_json::from_slice(&request_bytes)?;
    if request["schema_version"] != "eew.scedc-corpus-plan.request/1"
        || request["stage"] != "gate_a_development"
        || request["plan_id"] != configuration.corpus.plan_id
    {
        return Err("a matching Gate A development request is required".into());
    }
    let stations = request["stations"]
        .as_array()
        .ok_or("development stations absent")?;
    let mut declared = BTreeSet::new();
    for station in stations {
        if station["split_role"] != "development" {
            return Err("protected or unknown split roles cannot enter development".into());
        }
        if !declared.insert(
            station["station"]
                .as_str()
                .ok_or("development station absent")?,
        ) {
            return Err("development request repeats a station".into());
        }
    }
    if declared
        != configuration
            .stations
            .iter()
            .map(|item| item.station_id.as_str())
            .collect()
    {
        return Err("configured stations disagree with the development request".into());
    }
    let days = request["days"]
        .as_array()
        .ok_or("development days absent")?
        .iter()
        .map(development_day)
        .collect::<Result<Vec<_>, _>>()?;
    for interval in &configuration.intervals {
        if !days.iter().any(|&(start, end)| {
            interval.start_unix_nanos >= start && interval.end_exclusive_unix_nanos <= end
        }) {
            return Err("configured interval is outside the declared development days".into());
        }
    }
    for station in &configuration.stations {
        let declared = stations
            .iter()
            .find(|item| item["station"] == station.station_id)
            .ok_or("development station absent")?;
        let location = declared["location"]
            .as_str()
            .ok_or("development location absent")?;
        let location = if location.is_empty() { "--" } else { location };
        let channels = declared["channels"]
            .as_array()
            .ok_or("development channels absent")?;
        for stream in &station.streams {
            let parts = stream.fdsn.split('.').collect::<Vec<_>>();
            if parts.len() != 4
                || parts[2] != location
                || !channels
                    .iter()
                    .any(|channel| channel.as_str() == Some(parts[3]))
            {
                return Err(
                    "configured source is outside the declared development channels".into(),
                );
            }
        }
    }
    let receipt = verify_event_rich_receipt(&PathBuf::from(&fields[1]), &configuration)?;
    // Only header/provenance inspection occurs until every source record passes.
    // The scanner's historical report wrapper is not emitted or used as a trial.
    let (inspection, profile_rows) = inspect_development_configuration(
        &root,
        &receipt,
        &configuration,
        configuration_sha256.clone(),
        String::new(),
    )?;
    if inspection.qualified_records == 0
        || inspection.records_inspected != inspection.qualified_records
        || !inspection.retained_failures.is_empty()
        || inspection.unretained_failure_count != 0
    {
        writeln!(
            io::stderr().lock(),
            "development qualification: {} inspected, {} qualified, {} unretained failures; retained={}",
            inspection.records_inspected,
            inspection.qualified_records,
            inspection.unretained_failure_count,
            serde_json::to_string(&inspection.retained_failures)?
        )?;
        return Err("development header qualification failed before sample decoding".into());
    }
    let rows = build_plan_rows(&profile_rows, &configuration.intervals)?;
    // Bound discovery to one header per qualified profile, in configured
    // object/record order. Selection never depends on waveform amplitudes.
    let mut first_records_by_profile = BTreeMap::new();
    for row in &profile_rows {
        first_records_by_profile
            .entry(row.profile_id)
            .or_insert(row);
    }
    let topology = summarize_plan_rows(&rows, &configuration.intervals)?;
    let row_hash = domain_hash(
        RECORD_ROWS_HASH_DOMAIN,
        &rows.iter().map(|row| row.hash_row()).collect::<Vec<_>>(),
    )?;
    let plan = json!({
        "record_rows_count": rows.len(),
        "record_rows_sha256": row_hash,
        "profile_rows_sha256": domain_hash(b"eew-qualified-count-development-profile-rows-v1\0",
            &profile_rows.iter().map(|row| row.hash_row()).collect::<Vec<_>>())?,
        "candidate_valid_samples_by_stream": topology.candidate_valid_samples_by_stream,
    });
    writeln!(
        io::stderr().lock(),
        "development: {} headers qualified; {} records planned",
        inspection.qualified_records,
        rows.len()
    )?;
    let (prepared, observed_rows) = prepare_exp0017_inputs(&root, &receipt, &configuration, &rows)?;
    if domain_hash(
        RECORD_ROWS_HASH_DOMAIN,
        &observed_rows
            .iter()
            .map(RecordPlanRow::exp0014_hash_row)
            .collect::<Result<Vec<_>, _>>()?,
    )? != row_hash
    {
        return Err("development decoded topology disagrees with the header plan".into());
    }
    if candidate_run {
        return candidates::run(
            prepared,
            &topology.candidate_valid_samples_by_stream,
            &configuration,
            &configuration_sha256,
            &fields[5],
            &plan,
            &output,
        );
    }
    let processed = process_qualified_count_prepared_scoped(
        prepared,
        &topology.candidate_valid_samples_by_stream,
        initialization,
        true,
    )?;
    writeln!(
        io::stderr().lock(),
        "development: {} qualified-count streams processed",
        processed.len()
    )?;
    let design = processed
        .first()
        .ok_or("no development streams")?
        .passband_design;
    let mut admitted_streams = Vec::new();
    let mut candidate_streams = Vec::new();
    for stream in processed {
        if stream.passband_design != design {
            return Err("development stream filter designs disagree".into());
        }
        admitted_streams.push(Exp0018AdmittedStream {
            station_id: stream.station_id.clone(),
            fdsn: stream.fdsn.clone(),
            value_domain: "digital_counts",
            input_bases: stream.input_bases,
            frames: stream.admitted_frames,
            valid_samples: stream.valid_samples,
        });
        candidate_streams.push(Exp0018CandidateStream {
            station_id: stream.station_id,
            fdsn: stream.fdsn,
            value_domain: "digital_counts",
            frames: stream.candidate_frames,
            valid_samples: stream.valid_samples,
            product_statistics: stream.product_statistics,
        });
    }
    // Serialize the existing typed frames directly: conversion through Value
    // would reorder nested range fields that participate in topology hashes.
    let admitted = encode(&DevelopmentSidecar {
        schema_version: if anchored {
            "eew.qualified-count-development-admitted/2"
        } else {
            "eew.qualified-count-development-admitted/1"
        },
        development_only: true,
        configuration_sha256: &configuration_sha256,
        development_request_sha256: &fields[5],
        value_domain: "digital_counts",
        streams: admitted_streams,
    })?;
    let candidate = encode(&DevelopmentSidecar {
        schema_version: if anchored {
            "eew.qualified-count-development-candidate/2"
        } else {
            "eew.qualified-count-development-candidate/1"
        },
        development_only: true,
        configuration_sha256: &configuration_sha256,
        development_request_sha256: &fields[5],
        value_domain: "digital_counts",
        streams: candidate_streams,
    })?;
    let mut manifest_value = json!({
        "schema_version": if anchored { "eew.qualified-count-development-production/2" } else { "eew.qualified-count-development-production/1" },
        "miniseed_parser_identity": eew_ingest::MiniSeedAdmissionProfile::CurrentV2.parser_identity(),
        "development_only": true, "registered_experiment_run": false,
        "evidence_class": EVIDENCE_CLASS, "configuration_sha256": configuration_sha256,
        "development_request_sha256": fields[5],
        "receipt_sha256": configuration.corpus.acquisition_receipt_sha256,
        "plan": plan, "passband_design": design, "value_domain": "digital_counts",
        "sensitivity_applied": false, "response_removed": false, "lookahead_samples": 0,
        "profile_qualification": {
            "identity": "eew-core/qualified-count-development-profile-qualification/1",
            "additional_development_signature": DEVELOPMENT_PROFILE_97,
            "records_inspected": inspection.records_inspected,
            "qualified_records": inspection.qualified_records,
            "profile_counts": inspection.observed_profile_counts,
            "first_records_by_profile": first_records_by_profile,
            "completed_before_sample_decode": true,
        },
        "full_raw_decode_count": 1, "network_access": false,
        "protected_access": false, "public_redistribution_authorized": false,
        "maximum_production_directory_bytes": EXP0018_MAX_PRODUCTION_BYTES,
        "files": [
            {"relative_path": "admitted-integers.json", "artifact_kind": "development_admitted_counts",
                "sha256": sha256_hex(&admitted), "bytes": admitted.len()},
            {"relative_path": "candidate-values.json", "artifact_kind": "development_candidate_counts",
                "sha256": sha256_hex(&candidate), "bytes": candidate.len()},
        ],
    });
    if anchored {
        manifest_value["input_conditioning"] = json!(QUALIFIED_COUNT_ANCHOR_IDENTITY);
        manifest_value["product_pipeline_identity"] =
            json!(eew_core::QUALIFIED_COUNT_DEVELOPMENT_INPUT_IDENTITY);
    }
    let manifest = encode(&manifest_value)?;
    if manifest
        .len()
        .saturating_add(admitted.len())
        .saturating_add(candidate.len())
        > EXP0018_MAX_PRODUCTION_BYTES
    {
        return Err("development production artifacts exceed the 80 MiB limit".into());
    }
    write_exp0018_bundle(
        &output,
        &Exp0018ProductionBundle {
            manifest,
            admitted,
            candidate,
        },
    )
}

#[derive(Serialize)]
struct DevelopmentSidecar<'a, T> {
    schema_version: &'static str,
    development_only: bool,
    configuration_sha256: &'a str,
    development_request_sha256: &'a str,
    value_domain: &'static str,
    streams: Vec<T>,
}

fn encode<T: Serialize>(value: &T) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut bytes = serde_json::to_vec(value)?;
    bytes.push(b'\n');
    Ok(bytes)
}

fn development_day(value: &Value) -> Result<(i64, i64), Box<dyn Error>> {
    let text = value.as_str().ok_or("development day is not a string")?;
    let (year, ordinal) = text
        .split_once('-')
        .ok_or("development day must be YYYY-DDD")?;
    if year.len() != 4 || ordinal.len() != 3 {
        return Err("development day must be YYYY-DDD".into());
    }
    let year = year.parse::<i64>()?;
    let ordinal = ordinal.parse::<i64>()?;
    let year_days = |year: i64| {
        if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) {
            366
        } else {
            365
        }
    };
    if !(1970..2100).contains(&year) || !(1..=year_days(year)).contains(&ordinal) {
        return Err("development day is outside the supported calendar".into());
    }
    let prior_days = (1970..year).map(year_days).sum::<i64>() + ordinal - 1;
    let day_nanos = 86_400_000_000_000_i64;
    Ok((prior_days * day_nanos, (prior_days + 1) * day_nanos))
}
