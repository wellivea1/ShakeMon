//! Project-authored cross-language fixture for the EXP-0010 record/sample seam.
//!
//! This generator deliberately does not claim to be a scientific replay. It
//! emits bounded synthetic miniSEED 2 objects plus the exact production-side
//! timing/owner JSON shape consumed by the EXP-0010 Python evaluator.

use std::{
    error::Error,
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};

use eew_core::{
    ComponentSliceTimingObservation, ComponentTimingAlignment, ComponentWindowTimingBasis,
};
use eew_domain::UtcTimestamp;
use eew_ingest::TimingPrecisionBasis;
use serde::Serialize;

use super::{
    RECORD_SAMPLE_ALIGNMENT_IDENTITY, RECORD_SAMPLE_EXPORT_SCHEMA, RECORD_SAMPLE_EXPORTER_IDENTITY,
    SEMANTIC_TIMING_SCHEMA, StageTwoSemanticAlignmentTiming, find_repository_root, sha256_hex,
};

const FIXTURE_SCHEMA: &str = "eew.exp0010-public-cross-language-production/1";
const EXPECTED_SCHEMA: &str = "eew.exp0010-public-cross-language-expected/1";
const MANIFEST_SCHEMA: &str = "eew.exp0010-public-cross-language-manifest/1";
const GENERATOR_IDENTITY: &str = "eew-core/exp0010-public-cross-language-fixture/1";
const NATIVE_PERIOD_NANOS: i64 = 10_000_000;
const OUTPUT_PERIOD_NANOS: i64 = 20_000_000;
const RECORD_SAMPLES: u32 = 6;
const OUTPUT_SAMPLES: u32 = 6;
const VALID_FROM_OUTPUT_INDEX: u32 = 1;
const FIXED_QUANTUM_NANOS: u64 = 100_000;
const B1001_QUANTUM_NANOS: u64 = 1_000;
const REPRESENTATION_RESIDUAL_NANOS: i64 = 93_000;
const FIXED_FIXED_ALLOWANCE_NANOS: u64 = 200_001;
const FIXED_B1001_ALLOWANCE_NANOS: u64 = 101_001;
const BASE_RECORD: &[u8; 512] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/fixtures/miniseed-differential/v1/records/",
    "v2-int32-little-corrected.mseed"
));
const SOURCE_VALUES: [i32; 6] = [1, -2, 3, -4, 100_000, -100_000];

#[derive(Debug, Serialize)]
struct FixtureProductionCore {
    schema_version: &'static str,
    generator_identity: &'static str,
    production_schema: &'static str,
    production_exporter_identity: &'static str,
    alignment_identity: &'static str,
    timing_schema: &'static str,
    evidence_class: &'static str,
    native_sample_rate_hz: u32,
    target_sample_rate_hz: u32,
    output_to_native_index_factor: u32,
    intervals: Vec<FixtureInterval>,
    claim_limits: FixtureClaimLimits,
}

#[derive(Debug, Serialize)]
struct FixtureProduction {
    #[serde(flatten)]
    core: FixtureProductionCore,
    deterministic_summary_sha256: String,
}

#[derive(Debug, Serialize)]
struct FixtureInterval {
    interval_id: String,
    frames: Vec<FixtureFrame>,
}

#[derive(Debug, Serialize)]
struct FixtureFrame {
    station_id: String,
    window_index: i64,
    channels: Vec<FixtureChannel>,
}

#[derive(Debug, Serialize)]
struct FixtureChannel {
    fdsn: String,
    waveform_object_relative_path: String,
    waveform_object_sha256: String,
    selection_start_utc: UtcTimestamp,
    selection_end_exclusive_utc: UtcTimestamp,
    output_start_utc: UtcTimestamp,
    validity: FixtureValidity,
    semantic_alignment_timing: StageTwoSemanticAlignmentTiming,
    values: Vec<f64>,
}

#[derive(Clone, Copy, Debug, Serialize)]
struct FixtureValidity {
    valid_from_output_sample_index: u32,
}

#[derive(Clone, Copy, Debug, Serialize)]
struct FixtureClaimLimits {
    provider_data: bool,
    scientific_gate_result: bool,
    detector_or_picker_selection: bool,
    captured_or_modeled_latency: bool,
    warning_capability: bool,
    operational_qualification: bool,
}

#[derive(Debug, Serialize)]
struct ExpectedFixture {
    schema_version: &'static str,
    generator_identity: &'static str,
    station_count: usize,
    interval_count: usize,
    unique_stream_count: usize,
    frame_count: usize,
    channel_count: usize,
    candidate_target_count: usize,
    nonzero_warmup_channels: usize,
    left_boundary_overlap_objects: usize,
    right_boundary_overlap_objects: usize,
    representation_residual_nanos: i64,
    targets: Vec<ExpectedTarget>,
}

#[derive(Clone, Debug, Serialize)]
struct ExpectedTarget {
    interval_id: String,
    station_id: String,
    fdsn: String,
    output_index: u32,
    native_index: u32,
    capture_record_id: String,
    source_sample_index: u32,
    production_timestamp: i64,
    reference_timestamp: i64,
    signed_residual_nanos: i64,
    value: f64,
}

#[derive(Debug, Serialize)]
struct FixtureManifest {
    schema_version: &'static str,
    generator_identity: &'static str,
    production_file: &'static str,
    production_sha256: String,
    expected_file: &'static str,
    expected_sha256: String,
    object_count: usize,
    objects: Vec<FixtureObjectManifest>,
    provider_data: bool,
}

#[derive(Clone, Debug, Serialize)]
struct FixtureObjectManifest {
    relative_path: String,
    bytes: usize,
    sha256: String,
    record_sha256: [String; 2],
}

struct FixtureObject {
    relative_path: String,
    bytes: Vec<u8>,
    manifest: FixtureObjectManifest,
    first_record_sha256: String,
    second_record_sha256: String,
    selected_start_nanos: i64,
    observed_second_window_start_nanos: i64,
}

struct FixtureBundle {
    production: Vec<u8>,
    expected: Vec<u8>,
    manifest: Vec<u8>,
    objects: Vec<FixtureObject>,
}

pub(super) fn export(arguments: impl Iterator<Item = String>) -> Result<(), Box<dyn Error>> {
    let fields = arguments.collect::<Vec<_>>();
    if fields.len() != 1 {
        return Err(
            "usage: event-rich-exp0010-public-fixture <new-absolute-output-directory>".into(),
        );
    }
    let output = PathBuf::from(&fields[0]);
    if !output.is_absolute() {
        return Err("EXP-0010 public fixture output must be absolute".into());
    }
    if output.exists() {
        return Err("EXP-0010 public fixture output must be new and no-clobber".into());
    }
    let parent = output
        .parent()
        .ok_or("EXP-0010 public fixture output has no parent")?
        .canonicalize()?;
    if find_repository_root(&parent).is_some() {
        return Err(
            "refusing to generate the EXP-0010 public fixture inside a Git worktree".into(),
        );
    }

    let bundle = build_fixture()?;
    fs::create_dir(&output)?;
    fs::create_dir(output.join("objects"))?;
    for object in &bundle.objects {
        write_new(&output.join(&object.relative_path), &object.bytes)?;
    }
    write_new(&output.join("production.json"), &bundle.production)?;
    write_new(&output.join("expected.json"), &bundle.expected)?;
    write_new(&output.join("manifest.json"), &bundle.manifest)?;
    Ok(())
}

fn build_fixture() -> Result<FixtureBundle, Box<dyn Error>> {
    let intervals = [
        ("interval-a", 226_u16, 1_786_669_323_i64, 40_u16),
        ("interval-b", 227_u16, 1_786_755_723_i64, 52_u16),
    ];
    let stations = [("S001", 0_u16), ("S002", 1_u16)];
    let channels = ["HHZ", "HHN", "HHE"];
    let mut production_intervals = Vec::with_capacity(intervals.len());
    let mut targets = Vec::new();
    let mut objects = Vec::new();
    let mut sequence = 1_u32;

    for (interval_id, day, unix_second, base_fraction) in intervals {
        let mut frames = Vec::with_capacity(stations.len());
        for (station_id, station_fraction_offset) in stations {
            let fraction = base_fraction
                .checked_add(station_fraction_offset)
                .ok_or("fixture fraction overflow")?;
            let selected_start_nanos = unix_second
                .checked_mul(1_000_000_000)
                .and_then(|value| value.checked_add(i64::from(fraction) * 100_000))
                .ok_or("fixture timestamp overflow")?;
            let mut fixture_channels = Vec::with_capacity(channels.len());
            for channel in channels {
                let fdsn = format!("XF.{station_id}.00.{channel}");
                let object = build_object(
                    interval_id,
                    station_id,
                    channel,
                    day,
                    fraction,
                    sequence,
                    selected_start_nanos,
                )?;
                sequence = sequence.checked_add(2).ok_or("fixture sequence overflow")?;
                let timing = fixture_timing(&object)?;
                let output_values = output_values();
                for output_index in VALID_FROM_OUTPUT_INDEX..OUTPUT_SAMPLES {
                    targets.push(expected_target(
                        interval_id,
                        station_id,
                        &fdsn,
                        output_index,
                        &object,
                    )?);
                }
                fixture_channels.push(FixtureChannel {
                    fdsn,
                    waveform_object_relative_path: object.relative_path.clone(),
                    waveform_object_sha256: object.manifest.sha256.clone(),
                    selection_start_utc: utc(selected_start_nanos + NATIVE_PERIOD_NANOS)?,
                    selection_end_exclusive_utc: utc(
                        selected_start_nanos + 11 * NATIVE_PERIOD_NANOS
                    )?,
                    output_start_utc: utc(selected_start_nanos)?,
                    validity: FixtureValidity {
                        valid_from_output_sample_index: VALID_FROM_OUTPUT_INDEX,
                    },
                    semantic_alignment_timing: timing,
                    values: output_values.clone(),
                });
                objects.push(object);
            }
            frames.push(FixtureFrame {
                station_id: station_id.to_owned(),
                window_index: selected_start_nanos.div_euclid(1_000_000_000),
                channels: fixture_channels,
            });
        }
        production_intervals.push(FixtureInterval {
            interval_id: interval_id.to_owned(),
            frames,
        });
    }

    targets.sort_by(|left, right| {
        (
            left.interval_id.as_str(),
            left.station_id.as_str(),
            left.fdsn.as_str(),
            left.output_index,
        )
            .cmp(&(
                right.interval_id.as_str(),
                right.station_id.as_str(),
                right.fdsn.as_str(),
                right.output_index,
            ))
    });
    objects.sort_by(|left, right| left.relative_path.cmp(&right.relative_path));

    let core = FixtureProductionCore {
        schema_version: FIXTURE_SCHEMA,
        generator_identity: GENERATOR_IDENTITY,
        production_schema: RECORD_SAMPLE_EXPORT_SCHEMA,
        production_exporter_identity: RECORD_SAMPLE_EXPORTER_IDENTITY,
        alignment_identity: RECORD_SAMPLE_ALIGNMENT_IDENTITY,
        timing_schema: SEMANTIC_TIMING_SCHEMA,
        evidence_class: "registered_project_authored_synthetic_fault_injection",
        native_sample_rate_hz: 100,
        target_sample_rate_hz: 50,
        output_to_native_index_factor: 2,
        intervals: production_intervals,
        claim_limits: FixtureClaimLimits {
            provider_data: false,
            scientific_gate_result: false,
            detector_or_picker_selection: false,
            captured_or_modeled_latency: false,
            warning_capability: false,
            operational_qualification: false,
        },
    };
    let deterministic_summary_sha256 = sha256_hex(&serde_json::to_vec(&core)?);
    let production = encode_pretty(&FixtureProduction {
        core,
        deterministic_summary_sha256,
    })?;
    let expected = encode_pretty(&ExpectedFixture {
        schema_version: EXPECTED_SCHEMA,
        generator_identity: GENERATOR_IDENTITY,
        station_count: 2,
        interval_count: 2,
        unique_stream_count: 6,
        frame_count: 4,
        channel_count: 12,
        candidate_target_count: targets.len(),
        nonzero_warmup_channels: 12,
        left_boundary_overlap_objects: 12,
        right_boundary_overlap_objects: 12,
        representation_residual_nanos: REPRESENTATION_RESIDUAL_NANOS,
        targets,
    })?;
    let object_manifest = objects
        .iter()
        .map(|object| object.manifest.clone())
        .collect::<Vec<_>>();
    let manifest = encode_pretty(&FixtureManifest {
        schema_version: MANIFEST_SCHEMA,
        generator_identity: GENERATOR_IDENTITY,
        production_file: "production.json",
        production_sha256: sha256_hex(&production),
        expected_file: "expected.json",
        expected_sha256: sha256_hex(&expected),
        object_count: object_manifest.len(),
        objects: object_manifest,
        provider_data: false,
    })?;
    Ok(FixtureBundle {
        production,
        expected,
        manifest,
        objects,
    })
}

fn build_object(
    interval_id: &str,
    station_id: &str,
    channel: &str,
    day: u16,
    fraction: u16,
    sequence: u32,
    selected_start_nanos: i64,
) -> Result<FixtureObject, Box<dyn Error>> {
    let first = record_bytes(station_id, channel, day, fraction, sequence, false)?;
    let second_fraction = fraction
        .checked_add(600)
        .ok_or("fixture second-record fraction overflow")?;
    let second = record_bytes(
        station_id,
        channel,
        day,
        second_fraction,
        sequence.checked_add(1).ok_or("fixture sequence overflow")?,
        true,
    )?;
    let first_record_sha256 = sha256_hex(&first);
    let second_record_sha256 = sha256_hex(&second);
    let mut bytes = first;
    bytes.extend_from_slice(&second);
    let relative_path = format!("objects/{interval_id}-XF.{station_id}.00.{channel}.mseed");
    let object_sha256 = sha256_hex(&bytes);
    Ok(FixtureObject {
        relative_path: relative_path.clone(),
        manifest: FixtureObjectManifest {
            relative_path,
            bytes: bytes.len(),
            sha256: object_sha256,
            record_sha256: [first_record_sha256.clone(), second_record_sha256.clone()],
        },
        bytes,
        first_record_sha256,
        second_record_sha256,
        selected_start_nanos,
        observed_second_window_start_nanos: selected_start_nanos
            .checked_add(REPRESENTATION_RESIDUAL_NANOS)
            .ok_or("fixture observed start overflow")?,
    })
}

fn record_bytes(
    station_id: &str,
    channel: &str,
    day: u16,
    fraction: u16,
    sequence: u32,
    blockette_1001: bool,
) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut bytes = BASE_RECORD.to_vec();
    write_ascii(&mut bytes[0..6], &format!("{sequence:06}"))?;
    write_ascii(&mut bytes[8..13], station_id)?;
    write_ascii(&mut bytes[13..15], "00")?;
    write_ascii(&mut bytes[15..18], channel)?;
    write_ascii(&mut bytes[18..20], "XF")?;
    bytes[20..22].copy_from_slice(&2026_u16.to_be_bytes());
    bytes[22..24].copy_from_slice(&day.to_be_bytes());
    bytes[24] = 1;
    bytes[25] = 2;
    bytes[26] = 3;
    bytes[28..30].copy_from_slice(&fraction.to_be_bytes());
    bytes[36] = 0;
    bytes[40..44].copy_from_slice(&0_i32.to_be_bytes());
    if blockette_1001 {
        bytes[39] = 2;
        bytes[50..52].copy_from_slice(&56_u16.to_be_bytes());
        bytes[61] = u8::try_from(REPRESENTATION_RESIDUAL_NANOS / 1_000)?;
    } else {
        bytes[39] = 1;
        bytes[50..52].copy_from_slice(&0_u16.to_be_bytes());
        bytes[61] = 0;
    }
    Ok(bytes)
}

fn write_ascii(target: &mut [u8], value: &str) -> Result<(), Box<dyn Error>> {
    if !value.is_ascii() || value.len() > target.len() {
        return Err("fixture miniSEED identity field is invalid".into());
    }
    target.fill(b' ');
    target[..value.len()].copy_from_slice(value.as_bytes());
    Ok(())
}

fn fixture_timing(
    object: &FixtureObject,
) -> Result<StageTwoSemanticAlignmentTiming, Box<dyn Error>> {
    let selected_start = object.selected_start_nanos;
    let window_index = selected_start.div_euclid(1_000_000_000);
    let second_observed = object.observed_second_window_start_nanos;
    Ok(StageTwoSemanticAlignmentTiming {
        schema_version: SEMANTIC_TIMING_SCHEMA,
        alignment_identity: RECORD_SAMPLE_ALIGNMENT_IDENTITY,
        output_to_native_index_factor: 2,
        native_sample_count: 2 * RECORD_SAMPLES,
        input_timing_basis: ComponentWindowTimingBasis {
            reference_capture_record_id: object.first_record_sha256.clone(),
            window_index,
            window_start_utc: utc(selected_start)?,
            window_end_exclusive_utc: utc(
                selected_start + i64::from(2 * RECORD_SAMPLES) * NATIVE_PERIOD_NANOS
            )?,
            sample_rate_hz: 100,
            sample_period_nanos: u64::try_from(NATIVE_PERIOD_NANOS)?,
            phase_nanos: selected_start.rem_euclid(NATIVE_PERIOD_NANOS),
            timing_precision_basis: TimingPrecisionBasis::MiniSeed2FixedHeader,
            timing_quantum_nanos: FIXED_QUANTUM_NANOS,
            selection_identity: concat!(
                "per_channel_first_record_modal_rate_then_finest_precision_then_",
                "earliest_window_start_then_capture_id_v1"
            ),
        },
        input_slice_timing: vec![
            ComponentSliceTimingObservation {
                capture_record_id: object.first_record_sha256.clone(),
                source_first_index: 0,
                window_first_index: 0,
                count: RECORD_SAMPLES,
                observed_window_start_utc: utc(selected_start)?,
                observed_phase_nanos: selected_start.rem_euclid(NATIVE_PERIOD_NANOS),
                timing_precision_basis: TimingPrecisionBasis::MiniSeed2FixedHeader,
                timing_quantum_nanos: FIXED_QUANTUM_NANOS,
                residual_nanos: 0,
                allowed_residual_nanos: FIXED_FIXED_ALLOWANCE_NANOS,
                alignment: ComponentTimingAlignment::Exact,
            },
            ComponentSliceTimingObservation {
                capture_record_id: object.second_record_sha256.clone(),
                source_first_index: 0,
                window_first_index: RECORD_SAMPLES,
                count: RECORD_SAMPLES,
                observed_window_start_utc: utc(second_observed)?,
                observed_phase_nanos: second_observed.rem_euclid(NATIVE_PERIOD_NANOS),
                timing_precision_basis: TimingPrecisionBasis::MiniSeed2Blockette1001,
                timing_quantum_nanos: B1001_QUANTUM_NANOS,
                residual_nanos: REPRESENTATION_RESIDUAL_NANOS,
                allowed_residual_nanos: FIXED_B1001_ALLOWANCE_NANOS,
                alignment: ComponentTimingAlignment::WithinRepresentationalPrecision,
            },
        ],
    })
}

fn expected_target(
    interval_id: &str,
    station_id: &str,
    fdsn: &str,
    output_index: u32,
    object: &FixtureObject,
) -> Result<ExpectedTarget, Box<dyn Error>> {
    let native_index = output_index
        .checked_mul(2)
        .ok_or("fixture native index overflow")?;
    let (capture_record_id, source_sample_index, residual_nanos) = if native_index < RECORD_SAMPLES
    {
        (object.first_record_sha256.clone(), native_index, 0_i64)
    } else {
        (
            object.second_record_sha256.clone(),
            native_index - RECORD_SAMPLES,
            REPRESENTATION_RESIDUAL_NANOS,
        )
    };
    let production_timestamp = object
        .selected_start_nanos
        .checked_add(i64::from(output_index) * OUTPUT_PERIOD_NANOS)
        .ok_or("fixture production timestamp overflow")?;
    let reference_timestamp = production_timestamp
        .checked_add(residual_nanos)
        .ok_or("fixture reference timestamp overflow")?;
    let source_value = SOURCE_VALUES[usize::try_from(source_sample_index)?];
    Ok(ExpectedTarget {
        interval_id: interval_id.to_owned(),
        station_id: station_id.to_owned(),
        fdsn: fdsn.to_owned(),
        output_index,
        native_index,
        capture_record_id,
        source_sample_index,
        production_timestamp,
        reference_timestamp,
        signed_residual_nanos: residual_nanos,
        value: f64::from(source_value),
    })
}

fn output_values() -> Vec<f64> {
    (0..OUTPUT_SAMPLES)
        .map(|index| {
            let native = (index * 2) % RECORD_SAMPLES;
            f64::from(SOURCE_VALUES[usize::try_from(native).unwrap_or_default()])
        })
        .collect()
}

fn utc(nanos: i64) -> Result<UtcTimestamp, Box<dyn Error>> {
    Ok(UtcTimestamp::from_unix_nanos(nanos)?)
}

fn encode_pretty<T: Serialize>(value: &T) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut encoded = serde_json::to_vec_pretty(value)?;
    encoded.push(b'\n');
    Ok(encoded)
}

fn write_new(path: &Path, bytes: &[u8]) -> Result<(), Box<dyn Error>> {
    let mut output = OpenOptions::new().write(true).create_new(true).open(path)?;
    output.write_all(bytes)?;
    output.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixture_bundle_is_deterministic_and_contains_every_registered_shape()
    -> Result<(), Box<dyn Error>> {
        let first = build_fixture()?;
        let second = build_fixture()?;
        assert_eq!(first.production, second.production);
        assert_eq!(first.expected, second.expected);
        assert_eq!(first.manifest, second.manifest);
        assert_eq!(first.objects.len(), 12);
        assert!(
            first
                .objects
                .iter()
                .all(|object| object.bytes.len() == 1_024)
        );
        let expected: serde_json::Value = serde_json::from_slice(&first.expected)?;
        assert_eq!(expected["candidate_target_count"], 60);
        assert_eq!(expected["nonzero_warmup_channels"], 12);
        assert_eq!(expected["representation_residual_nanos"], 93_000);
        Ok(())
    }
}
