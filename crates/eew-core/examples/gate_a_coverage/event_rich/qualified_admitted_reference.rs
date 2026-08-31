//! EXP-0014 exact-profile preflight and admitted-sample reference contracts.
//!
//! The preflight walks only immutable object identities and strictly validated
//! miniSEED headers. It never invokes the waveform sample decoder and emits no
//! amplitude. Unknown or ambiguous profiles produce a complete bounded
//! `insufficient_evidence` artifact that downstream planning must refuse.

use std::{
    collections::BTreeMap,
    error::Error,
    fs,
    path::{Path, PathBuf},
};

use eew_core::{ArchiveRecordWalker, find_repository_root};
use eew_domain::ContentHash;
use eew_ingest::{
    MINISEED_PROFILE_INSPECTION_IDENTITY, MiniSeedByteOrder, MiniSeedEncoding, MiniSeedLimits,
    MiniSeedProfileInspection, MiniSeedVersion, inspect_miniseed_profile,
};
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::{
    ConfiguredRole, EventRichConfiguration, read_event_rich_object, sha256_hex, validate_sha256,
    verify_event_rich_receipt, write_result_to_path,
};
use super::{PROVIDER_ID, load_configuration};

pub(super) const EXP0014_REGISTRATION_SHA256: &str =
    "13f240c8d8a6e5046a3e3699c76643962b3350351115b2aa802f0f90ca555734";
pub(super) const PROFILE_PREFLIGHT_SCHEMA: &str =
    "eew.exp0014-qualified-admitted-sample-profile-preflight/1";
pub(super) const PROFILE_PREFLIGHT_IDENTITY: &str =
    "eew-core/exp0014-qualified-admitted-sample-profile-preflight/1";
pub(super) const PLAN_SCHEMA: &str = "eew.exp0014-qualified-admitted-sample-typed-reference-plan/1";
pub(super) const PLAN_IDENTITY: &str =
    "eew-reference/exp0014-qualified-admitted-sample-typed-reference-plan/1";
pub(super) const PRODUCTION_SCHEMA: &str =
    "eew.exp0014-qualified-admitted-sample-typed-production/1";
pub(super) const PRODUCTION_IDENTITY: &str =
    "eew-core/exp0014-qualified-admitted-sample-typed-production-export/1";
pub(super) const RECORD_ROWS_HASH_DOMAIN: &[u8] =
    b"eew-exp0014-qualified-admitted-sample-typed-reference-record-rows-v1\0";
pub(super) const PLAN_SUMMARY_HASH_DOMAIN: &[u8] =
    b"eew-exp0014-qualified-admitted-sample-typed-reference-plan-v1\0";
pub(super) const PROFILE_ROWS_HASH_DOMAIN: &[u8] =
    b"eew-exp0014-qualified-admitted-sample-profile-rows-v1\0";
pub(super) const PROFILE_OBJECTS_HASH_DOMAIN: &[u8] =
    b"eew-exp0014-qualified-admitted-sample-profile-objects-v1\0";
pub(super) const PROFILE_PREFLIGHT_SUMMARY_HASH_DOMAIN: &[u8] =
    b"eew-exp0014-qualified-admitted-sample-profile-preflight-v1\0";
const OUTPUT_ENVIRONMENT: &str = "EEW_GATE_A_EXP0014_PROFILE_PREFLIGHT_PATH";
const EVIDENCE_CLASS: &str = "historical_scientific_replay_without_latency_claim";
const MAX_PREFLIGHT_BYTES: usize = 16 * 1_048_576;
const MAX_RETAINED_FAILURES: usize = 16;
const NATIVE_SAMPLE_RATE_HZ: f64 = 100.0;

pub(super) const STEIM2_PROFILE_ID: &str = "v2_steim2_big_512_b1000_b1001";
pub(super) const INT16_PROFILE_ID: &str = "v2_int16_big_512_b1000_b1001";

#[derive(Clone, Copy, Debug, Serialize)]
struct QualifiedProfile {
    profile_id: &'static str,
    format_version: &'static str,
    data_quality_indicator: &'static str,
    encoding: &'static str,
    encoding_code: u8,
    byte_order: &'static str,
    record_length_bytes: usize,
    fixed_header_bytes: usize,
    data_offset_bytes: usize,
    blockette_count: usize,
    blockette_chain: [u16; 2],
    blockette_1000_word_order: u8,
    blockette_1000_record_length_exponent: u8,
    blockette_1000_reserved: u8,
    sample_rate_factor: i16,
    sample_rate_multiplier: i16,
    effective_sample_rate_hz: f64,
    timing_correction_units_100_microseconds: i32,
    activity_time_correction_applied: bool,
    io_clock_locked: bool,
    data_quality_flags: u8,
    blockette_1001_required: bool,
    blockette_1001_microsecond_correction: i8,
    blockette_1001_reserved: u8,
    timing_quality_minimum: u8,
    timing_quality_maximum: u8,
    blockette_1001_frame_count: u8,
    timing_precision_basis: &'static str,
    timing_quantum_nanos: u64,
    sample_count_minimum: usize,
    sample_count_maximum: usize,
    official_libmseed_public_case: &'static str,
    secondary_decoder: &'static str,
}

const QUALIFIED_PROFILES: [QualifiedProfile; 2] = [
    QualifiedProfile {
        profile_id: STEIM2_PROFILE_ID,
        format_version: "v2",
        data_quality_indicator: "D",
        encoding: "steim2",
        encoding_code: 11,
        byte_order: "big",
        record_length_bytes: 512,
        fixed_header_bytes: 48,
        data_offset_bytes: 64,
        blockette_count: 2,
        blockette_chain: [1000, 1001],
        blockette_1000_word_order: 1,
        blockette_1000_record_length_exponent: 9,
        blockette_1000_reserved: 0,
        sample_rate_factor: 100,
        sample_rate_multiplier: 1,
        effective_sample_rate_hz: NATIVE_SAMPLE_RATE_HZ,
        timing_correction_units_100_microseconds: 0,
        activity_time_correction_applied: false,
        io_clock_locked: true,
        data_quality_flags: 0,
        blockette_1001_required: true,
        blockette_1001_microsecond_correction: 0,
        blockette_1001_reserved: 0,
        timing_quality_minimum: 0,
        timing_quality_maximum: 100,
        blockette_1001_frame_count: 0,
        timing_precision_basis: "mini_seed2_blockette1001",
        timing_quantum_nanos: 1_000,
        sample_count_minimum: 1,
        sample_count_maximum: 200,
        official_libmseed_public_case: "v2-steim2-big-multiframe",
        secondary_decoder: "ObsPy 1.5.0",
    },
    QualifiedProfile {
        profile_id: INT16_PROFILE_ID,
        format_version: "v2",
        data_quality_indicator: "D",
        encoding: "int16",
        encoding_code: 1,
        byte_order: "big",
        record_length_bytes: 512,
        fixed_header_bytes: 48,
        data_offset_bytes: 64,
        blockette_count: 2,
        blockette_chain: [1000, 1001],
        blockette_1000_word_order: 1,
        blockette_1000_record_length_exponent: 9,
        blockette_1000_reserved: 0,
        sample_rate_factor: 100,
        sample_rate_multiplier: 1,
        effective_sample_rate_hz: NATIVE_SAMPLE_RATE_HZ,
        timing_correction_units_100_microseconds: 0,
        activity_time_correction_applied: false,
        io_clock_locked: true,
        data_quality_flags: 0,
        blockette_1001_required: true,
        blockette_1001_microsecond_correction: 0,
        blockette_1001_reserved: 0,
        timing_quality_minimum: 0,
        timing_quality_maximum: 100,
        blockette_1001_frame_count: 0,
        timing_precision_basis: "mini_seed2_blockette1001",
        timing_quantum_nanos: 1_000,
        sample_count_minimum: 1,
        sample_count_maximum: 200,
        official_libmseed_public_case: "v2-int16-big",
        secondary_decoder: "ObsPy 1.5.0",
    },
];

pub(super) fn qualified_profiles_json() -> Result<serde_json::Value, serde_json::Error> {
    serde_json::to_value(QUALIFIED_PROFILES)
}

#[derive(Clone, Debug)]
struct ProfileHashRow {
    station_id: String,
    interval_id: String,
    fdsn: String,
    object_sha256: String,
    archive_record_ordinal: u64,
    record_offset_bytes: usize,
    record_sha256: String,
    profile_id: &'static str,
    record_length_bytes: usize,
    start_time_unix_nanos: i64,
    expected_next_sample_time_unix_nanos: i64,
    sample_count: usize,
    timing_quality_percent: u8,
    activity_flags: u8,
    io_clock_flags: u8,
    data_quality_flags: u8,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct QualifiedRecordProfile {
    pub(super) archive_record_ordinal: u64,
    pub(super) record_offset_bytes: usize,
    pub(super) record_sha256: String,
    pub(super) profile_id: &'static str,
}

impl ProfileHashRow {
    fn hash_row(&self) -> serde_json::Value {
        serde_json::json!([
            self.station_id,
            self.interval_id,
            self.fdsn,
            self.object_sha256,
            self.archive_record_ordinal,
            self.record_offset_bytes,
            self.record_sha256,
            self.profile_id,
            self.record_length_bytes,
            self.start_time_unix_nanos,
            self.expected_next_sample_time_unix_nanos,
            self.sample_count,
            self.timing_quality_percent,
            self.activity_flags,
            self.io_clock_flags,
            self.data_quality_flags,
        ])
    }
}

#[derive(Clone, Debug, Serialize)]
struct ProfileObjectSummary {
    station_id: String,
    interval_id: String,
    fdsn: String,
    object_sha256: String,
    object_bytes: usize,
    records_inspected: u64,
    qualified_records: u64,
    profile_counts: BTreeMap<&'static str, u64>,
    first_record_start_unix_nanos: Option<i64>,
    last_record_end_exclusive_unix_nanos: Option<i64>,
    profile_rows_sha256: String,
    failures: u64,
}

impl ProfileObjectSummary {
    fn hash_row(&self) -> serde_json::Value {
        serde_json::json!([
            self.station_id,
            self.interval_id,
            self.fdsn,
            self.object_sha256,
            self.object_bytes,
            self.records_inspected,
            self.qualified_records,
            self.profile_counts,
            self.first_record_start_unix_nanos,
            self.last_record_end_exclusive_unix_nanos,
            self.profile_rows_sha256,
            self.failures,
        ])
    }
}

#[derive(Clone, Debug, Serialize)]
struct ProfileFailure {
    station_id: String,
    interval_id: String,
    fdsn: String,
    object_sha256: String,
    archive_record_ordinal: Option<u64>,
    record_sha256: Option<String>,
    reason: &'static str,
}

#[derive(Clone, Copy, Debug, Serialize)]
struct ClaimLimits {
    waveform_amplitudes_accessed: bool,
    full_sample_decode_used: bool,
    profile_substitution_or_addition_authorized: bool,
    natural_waveform_suitability: bool,
    universal_miniseed_equivalence: bool,
    detector_or_picker_selection: bool,
    captured_or_modeled_latency: bool,
    warning_capability: bool,
    operational_qualification: bool,
}

#[derive(Debug, Serialize)]
struct ProfilePreflightCore {
    schema_version: &'static str,
    inspector_identity: &'static str,
    header_inspection_identity: &'static str,
    evidence_class: &'static str,
    experiment_id: &'static str,
    exp0014_registration_sha256: String,
    configuration_sha256: String,
    receipt_sha256: String,
    provider_id: &'static str,
    qualified_profiles: [QualifiedProfile; 2],
    object_summaries: Vec<ProfileObjectSummary>,
    object_summaries_sha256: String,
    observed_profile_counts: BTreeMap<&'static str, u64>,
    records_inspected: u64,
    qualified_records: u64,
    profile_rows_sha256: String,
    retained_failures: Vec<ProfileFailure>,
    unretained_failure_count: u64,
    verdict: &'static str,
    claim_limits: ClaimLimits,
}

#[derive(Debug, Serialize)]
struct ProfilePreflight {
    #[serde(flatten)]
    core: ProfilePreflightCore,
    deterministic_summary_sha256: String,
}

pub(super) fn export_profile_preflight(
    arguments: impl Iterator<Item = String>,
) -> Result<(), Box<dyn Error>> {
    let output = std::env::var_os(OUTPUT_ENVIRONMENT)
        .map(PathBuf::from)
        .ok_or_else(|| format!("{OUTPUT_ENVIRONMENT} is required"))?;
    require_fresh_output_path(&output)?;
    let json = build_profile_preflight(arguments)?;
    write_result_to_path(&output, &json)
}

pub(super) fn build_profile_preflight(
    arguments: impl Iterator<Item = String>,
) -> Result<Vec<u8>, Box<dyn Error>> {
    let fields = arguments.collect::<Vec<_>>();
    if fields.len() != 5 {
        return Err(concat!(
            "usage: gate_a_coverage event-rich-exp0014-profile-preflight ",
            "<private-object-root> <private-acquisition-receipt> ",
            "<run-configuration-json> <run-configuration-sha256> ",
            "<exp0014-registration-sha256>"
        )
        .into());
    }
    let root = PathBuf::from(&fields[0]).canonicalize()?;
    if !root.is_dir() || find_repository_root(&root).is_some() {
        return Err("EXP-0014 object root must be an outside-Git directory".into());
    }
    let receipt_path = PathBuf::from(&fields[1]);
    let configuration_path = PathBuf::from(&fields[2]);
    let expected_configuration_sha256 = &fields[3];
    let registration_sha256 = &fields[4];
    validate_sha256(registration_sha256)?;
    if registration_sha256 != EXP0014_REGISTRATION_SHA256 {
        return Err("EXP-0014 registration hash is not the frozen identity".into());
    }
    let (configuration, configuration_sha256) =
        load_configuration(&configuration_path, expected_configuration_sha256)?;
    let receipt = verify_event_rich_receipt(&receipt_path, &configuration)?;
    let core = inspect_configuration(
        &root,
        &receipt,
        &configuration,
        configuration_sha256,
        registration_sha256.clone(),
    )?;
    let deterministic_summary_sha256 = preflight_summary_hash(&core)?;
    let mut json = serde_json::to_vec_pretty(&ProfilePreflight {
        core,
        deterministic_summary_sha256,
    })?;
    json.push(b'\n');
    if json.len() > MAX_PREFLIGHT_BYTES {
        return Err(format!(
            "EXP-0014 profile preflight is {} bytes; maximum is {MAX_PREFLIGHT_BYTES}",
            json.len()
        )
        .into());
    }
    Ok(json)
}

fn inspect_configuration(
    root: &Path,
    receipt: &super::VerifiedEventRichReceipt,
    configuration: &EventRichConfiguration,
    configuration_sha256: String,
    registration_sha256: String,
) -> Result<ProfilePreflightCore, Box<dyn Error>> {
    if configuration.native_sample_rate_hz != 100 {
        return Err("EXP-0014 configuration is not native 100 Hz".into());
    }
    let mut object_summaries = Vec::new();
    let mut all_rows = Vec::new();
    let mut observed_profile_counts = BTreeMap::<&'static str, u64>::new();
    let mut retained_failures = Vec::new();
    let mut total_failures = 0_u64;
    for station in &configuration.stations {
        let vertical = station
            .streams
            .iter()
            .filter(|stream| stream.role == ConfiguredRole::Vertical)
            .collect::<Vec<_>>();
        if vertical.len() != 1 {
            return Err("EXP-0014 requires one exact vertical stream per station".into());
        }
        let stream = vertical[0];
        for object in &stream.objects {
            let bytes = read_event_rich_object(root, receipt, &object.key, &object.content_sha256)?;
            let mut walker = ArchiveRecordWalker::new(&bytes);
            let mut object_rows = Vec::new();
            let mut profile_counts = BTreeMap::<&'static str, u64>::new();
            let mut records_inspected = 0_u64;
            let mut qualified_records = 0_u64;
            let mut failures = 0_u64;
            let mut offset = 0_usize;
            let mut first_start = None;
            let mut last_end = None;
            while let Some(next) = walker.next_record() {
                let (ordinal, record_bytes) = match next {
                    Ok(value) => value,
                    Err(_) => {
                        total_failures = total_failures
                            .checked_add(1)
                            .ok_or("EXP-0014 failure count overflow")?;
                        failures = failures
                            .checked_add(1)
                            .ok_or("EXP-0014 failure count overflow")?;
                        retain_failure(
                            &mut retained_failures,
                            ProfileFailure {
                                station_id: station.station_id.clone(),
                                interval_id: object.interval_id.clone(),
                                fdsn: stream.fdsn.clone(),
                                object_sha256: object.content_sha256.clone(),
                                archive_record_ordinal: None,
                                record_sha256: None,
                                reason: "record_framing_rejected",
                            },
                        );
                        break;
                    }
                };
                records_inspected = records_inspected
                    .checked_add(1)
                    .ok_or("EXP-0014 record count overflow")?;
                let inspection =
                    match inspect_miniseed_profile(record_bytes, MiniSeedLimits::default()) {
                        Ok(value) => value,
                        Err(_) => {
                            total_failures = total_failures
                                .checked_add(1)
                                .ok_or("EXP-0014 failure count overflow")?;
                            failures = failures
                                .checked_add(1)
                                .ok_or("EXP-0014 failure count overflow")?;
                            retain_failure(
                                &mut retained_failures,
                                ProfileFailure {
                                    station_id: station.station_id.clone(),
                                    interval_id: object.interval_id.clone(),
                                    fdsn: stream.fdsn.clone(),
                                    object_sha256: object.content_sha256.clone(),
                                    archive_record_ordinal: Some(ordinal),
                                    record_sha256: Some(sha256_hex(record_bytes)),
                                    reason: "header_preflight_rejected",
                                },
                            );
                            offset = offset
                                .checked_add(record_bytes.len())
                                .ok_or("EXP-0014 record offset overflow")?;
                            continue;
                        }
                    };
                let observed_fdsn = inspection_fdsn(&inspection);
                if observed_fdsn != stream.fdsn {
                    total_failures = total_failures
                        .checked_add(1)
                        .ok_or("EXP-0014 failure count overflow")?;
                    failures = failures
                        .checked_add(1)
                        .ok_or("EXP-0014 failure count overflow")?;
                    retain_failure(
                        &mut retained_failures,
                        ProfileFailure {
                            station_id: station.station_id.clone(),
                            interval_id: object.interval_id.clone(),
                            fdsn: stream.fdsn.clone(),
                            object_sha256: object.content_sha256.clone(),
                            archive_record_ordinal: Some(ordinal),
                            record_sha256: Some(inspection.raw_sha256.to_hex()),
                            reason: "stream_identity_mismatch",
                        },
                    );
                    offset = offset
                        .checked_add(record_bytes.len())
                        .ok_or("EXP-0014 record offset overflow")?;
                    continue;
                }
                let profile_id = match classify_profile(&inspection) {
                    Ok(value) => value,
                    Err(reason) => {
                        total_failures = total_failures
                            .checked_add(1)
                            .ok_or("EXP-0014 failure count overflow")?;
                        failures = failures
                            .checked_add(1)
                            .ok_or("EXP-0014 failure count overflow")?;
                        retain_failure(
                            &mut retained_failures,
                            ProfileFailure {
                                station_id: station.station_id.clone(),
                                interval_id: object.interval_id.clone(),
                                fdsn: stream.fdsn.clone(),
                                object_sha256: object.content_sha256.clone(),
                                archive_record_ordinal: Some(ordinal),
                                record_sha256: Some(inspection.raw_sha256.to_hex()),
                                reason,
                            },
                        );
                        offset = offset
                            .checked_add(record_bytes.len())
                            .ok_or("EXP-0014 record offset overflow")?;
                        continue;
                    }
                };
                qualified_records = qualified_records
                    .checked_add(1)
                    .ok_or("EXP-0014 qualified count overflow")?;
                *profile_counts.entry(profile_id).or_default() = profile_counts
                    .get(profile_id)
                    .copied()
                    .unwrap_or_default()
                    .checked_add(1)
                    .ok_or("EXP-0014 profile count overflow")?;
                *observed_profile_counts.entry(profile_id).or_default() = observed_profile_counts
                    .get(profile_id)
                    .copied()
                    .unwrap_or_default()
                    .checked_add(1)
                    .ok_or("EXP-0014 profile count overflow")?;
                let timing_quality_percent = inspection
                    .timing_quality
                    .timing_quality_percent
                    .ok_or("qualified EXP-0014 profile has no timing quality")?;
                first_start.get_or_insert(inspection.start_time_utc.unix_nanos());
                last_end = Some(inspection.expected_next_sample_time_utc.unix_nanos());
                object_rows.push(ProfileHashRow {
                    station_id: station.station_id.clone(),
                    interval_id: object.interval_id.clone(),
                    fdsn: stream.fdsn.clone(),
                    object_sha256: object.content_sha256.clone(),
                    archive_record_ordinal: ordinal,
                    record_offset_bytes: offset,
                    record_sha256: inspection.raw_sha256.to_hex(),
                    profile_id,
                    record_length_bytes: inspection.record_length_bytes,
                    start_time_unix_nanos: inspection.start_time_utc.unix_nanos(),
                    expected_next_sample_time_unix_nanos: inspection
                        .expected_next_sample_time_utc
                        .unix_nanos(),
                    sample_count: inspection.sample_count,
                    timing_quality_percent,
                    activity_flags: inspection.timing_quality.activity_flags,
                    io_clock_flags: inspection.timing_quality.io_clock_flags,
                    data_quality_flags: inspection.timing_quality.data_quality_flags,
                });
                offset = offset
                    .checked_add(record_bytes.len())
                    .ok_or("EXP-0014 record offset overflow")?;
            }
            let object_row_values = object_rows
                .iter()
                .map(ProfileHashRow::hash_row)
                .collect::<Vec<_>>();
            let profile_rows_sha256 = domain_hash(PROFILE_ROWS_HASH_DOMAIN, &object_row_values)?;
            all_rows.extend(object_rows);
            object_summaries.push(ProfileObjectSummary {
                station_id: station.station_id.clone(),
                interval_id: object.interval_id.clone(),
                fdsn: stream.fdsn.clone(),
                object_sha256: object.content_sha256.clone(),
                object_bytes: bytes.len(),
                records_inspected,
                qualified_records,
                profile_counts,
                first_record_start_unix_nanos: first_start,
                last_record_end_exclusive_unix_nanos: last_end,
                profile_rows_sha256,
                failures,
            });
        }
    }
    object_summaries.sort_by(|left, right| {
        (
            left.station_id.as_str(),
            left.interval_id.as_str(),
            left.fdsn.as_str(),
            left.object_sha256.as_str(),
        )
            .cmp(&(
                right.station_id.as_str(),
                right.interval_id.as_str(),
                right.fdsn.as_str(),
                right.object_sha256.as_str(),
            ))
    });
    all_rows.sort_by(|left, right| {
        (
            left.station_id.as_str(),
            left.interval_id.as_str(),
            left.fdsn.as_str(),
            left.archive_record_ordinal,
        )
            .cmp(&(
                right.station_id.as_str(),
                right.interval_id.as_str(),
                right.fdsn.as_str(),
                right.archive_record_ordinal,
            ))
    });
    let profile_rows_sha256 = domain_hash(
        PROFILE_ROWS_HASH_DOMAIN,
        &all_rows
            .iter()
            .map(ProfileHashRow::hash_row)
            .collect::<Vec<_>>(),
    )?;
    let object_summaries_sha256 = domain_hash(
        PROFILE_OBJECTS_HASH_DOMAIN,
        &object_summaries
            .iter()
            .map(ProfileObjectSummary::hash_row)
            .collect::<Vec<_>>(),
    )?;
    let records_inspected = object_summaries.iter().try_fold(0_u64, |total, item| {
        total
            .checked_add(item.records_inspected)
            .ok_or("EXP-0014 record total overflow")
    })?;
    let qualified_records = object_summaries.iter().try_fold(0_u64, |total, item| {
        total
            .checked_add(item.qualified_records)
            .ok_or("EXP-0014 qualified total overflow")
    })?;
    let verdict = if total_failures == 0 && records_inspected == qualified_records {
        "pass"
    } else {
        "insufficient_evidence"
    };
    let retained_failure_count = u64::try_from(retained_failures.len())?;
    Ok(ProfilePreflightCore {
        schema_version: PROFILE_PREFLIGHT_SCHEMA,
        inspector_identity: PROFILE_PREFLIGHT_IDENTITY,
        header_inspection_identity: MINISEED_PROFILE_INSPECTION_IDENTITY,
        evidence_class: EVIDENCE_CLASS,
        experiment_id: "EXP-0014",
        exp0014_registration_sha256: registration_sha256,
        configuration_sha256,
        receipt_sha256: configuration.corpus.acquisition_receipt_sha256.clone(),
        provider_id: PROVIDER_ID,
        qualified_profiles: QUALIFIED_PROFILES,
        object_summaries,
        object_summaries_sha256,
        observed_profile_counts,
        records_inspected,
        qualified_records,
        profile_rows_sha256,
        retained_failures,
        unretained_failure_count: total_failures.saturating_sub(retained_failure_count),
        verdict,
        claim_limits: ClaimLimits {
            waveform_amplitudes_accessed: false,
            full_sample_decode_used: false,
            profile_substitution_or_addition_authorized: false,
            natural_waveform_suitability: false,
            universal_miniseed_equivalence: false,
            detector_or_picker_selection: false,
            captured_or_modeled_latency: false,
            warning_capability: false,
            operational_qualification: false,
        },
    })
}

pub(super) fn classify_profile(
    inspection: &MiniSeedProfileInspection,
) -> Result<&'static str, &'static str> {
    let profile = inspection
        .mini_seed_2
        .as_ref()
        .ok_or("unqualified_version_or_header_topology")?;
    let timing = inspection.timing_quality;
    let common = inspection.version == MiniSeedVersion::V2
        && inspection.data_quality_indicator == Some('D')
        && inspection.byte_order == MiniSeedByteOrder::Big
        && inspection.record_length_bytes == 512
        && inspection.effective_sample_rate_hz == NATIVE_SAMPLE_RATE_HZ
        && (1..=200).contains(&inspection.sample_count)
        && inspection.applied_time_correction_nanos == 0
        && profile.fixed_header_bytes == 48
        && profile.data_offset_bytes == 64
        && profile.first_blockette_offset_bytes == 48
        && profile.blockette_count == 2
        && profile.blockette_types == [1000, 1001]
        && profile.sample_rate_factor == 100
        && profile.sample_rate_multiplier == 1
        && profile.time_correction_units_100_microseconds == 0
        && profile.blockette_1000_word_order == 1
        && profile.blockette_1000_record_length_exponent == 9
        && profile.blockette_1000_reserved == 0
        && profile.blockette_1001_microsecond_correction == Some(0)
        && profile.blockette_1001_reserved == Some(0)
        && timing.activity_flags & 0x02 == 0
        && timing.io_clock_flags & 0x20 != 0
        && timing.data_quality_flags == 0
        && timing
            .timing_quality_percent
            .is_some_and(|value| value <= 100)
        && timing.blockette_1001_frame_count == Some(0)
        && timing.v3_flags == 0;
    if !common {
        return Err("unqualified_profile_fields");
    }
    match inspection.encoding {
        MiniSeedEncoding::Steim2 => Ok(STEIM2_PROFILE_ID),
        MiniSeedEncoding::Int16 => Ok(INT16_PROFILE_ID),
        _ => Err("unqualified_encoding"),
    }
}

pub(super) fn inspect_qualified_records(
    bytes: &[u8],
) -> Result<Vec<QualifiedRecordProfile>, Box<dyn Error>> {
    let mut walker = ArchiveRecordWalker::new(bytes);
    let mut offset = 0_usize;
    let mut records = Vec::new();
    while let Some(next) = walker.next_record() {
        let (archive_record_ordinal, record_bytes) = next?;
        let inspection = inspect_miniseed_profile(record_bytes, MiniSeedLimits::default())?;
        let profile_id = classify_profile(&inspection)
            .map_err(|reason| format!("EXP-0014 full-decode preflight observed {reason}"))?;
        records.push(QualifiedRecordProfile {
            archive_record_ordinal,
            record_offset_bytes: offset,
            record_sha256: inspection.raw_sha256.to_hex(),
            profile_id,
        });
        offset = offset
            .checked_add(record_bytes.len())
            .ok_or("EXP-0014 record offset overflow")?;
    }
    if records.is_empty() || offset != bytes.len() {
        return Err("EXP-0014 qualified record walk is incomplete".into());
    }
    Ok(records)
}

fn inspection_fdsn(value: &MiniSeedProfileInspection) -> String {
    let source = &value.source;
    let location = if source.location().is_empty() {
        "--"
    } else {
        source.location()
    };
    format!(
        "{}.{}.{}.{}",
        source.network(),
        source.station(),
        location,
        source.channel()
    )
}

fn retain_failure(destination: &mut Vec<ProfileFailure>, failure: ProfileFailure) {
    if destination.len() < MAX_RETAINED_FAILURES {
        destination.push(failure);
    }
}

fn preflight_summary_hash(core: &ProfilePreflightCore) -> Result<String, Box<dyn Error>> {
    let failures = core
        .retained_failures
        .iter()
        .map(|failure| {
            serde_json::json!([
                failure.station_id,
                failure.interval_id,
                failure.fdsn,
                failure.object_sha256,
                failure.archive_record_ordinal,
                failure.record_sha256,
                failure.reason,
            ])
        })
        .collect::<Vec<_>>();
    let claims = serde_json::json!([
        core.claim_limits.waveform_amplitudes_accessed,
        core.claim_limits.full_sample_decode_used,
        core.claim_limits
            .profile_substitution_or_addition_authorized,
        core.claim_limits.natural_waveform_suitability,
        core.claim_limits.universal_miniseed_equivalence,
        core.claim_limits.detector_or_picker_selection,
        core.claim_limits.captured_or_modeled_latency,
        core.claim_limits.warning_capability,
        core.claim_limits.operational_qualification,
    ]);
    domain_hash(
        PROFILE_PREFLIGHT_SUMMARY_HASH_DOMAIN,
        &serde_json::json!([
            core.schema_version,
            core.inspector_identity,
            core.header_inspection_identity,
            core.exp0014_registration_sha256,
            core.configuration_sha256,
            core.receipt_sha256,
            core.object_summaries_sha256,
            core.observed_profile_counts,
            core.records_inspected,
            core.qualified_records,
            core.profile_rows_sha256,
            failures,
            core.unretained_failure_count,
            core.verdict,
            claims,
        ]),
    )
}

fn domain_hash<T: Serialize>(domain: &[u8], value: &T) -> Result<String, Box<dyn Error>> {
    let bytes = serde_json::to_vec(value)?;
    let mut hasher = Sha256::new();
    hasher.update(domain);
    hasher.update(bytes);
    Ok(ContentHash::from_bytes(hasher.finalize().into()).to_hex())
}

fn require_fresh_output_path(path: &Path) -> Result<(), Box<dyn Error>> {
    if !path.is_absolute() || path.exists() {
        return Err("EXP-0014 profile-preflight output must be a new absolute path".into());
    }
    let parent = path
        .parent()
        .ok_or("EXP-0014 profile-preflight output has no parent")?
        .canonicalize()?;
    if !parent.is_dir() || find_repository_root(&parent).is_some() {
        return Err("EXP-0014 profile-preflight parent must be outside Git".into());
    }
    if fs::read_dir(&parent)?.next().transpose()?.is_some() {
        return Err("EXP-0014 profile-preflight parent must be freshly empty".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use miniseed_rs::{ByteOrder, EncodingFormat, MseedRecord, NanoTime, Samples, encode};

    fn record(encoding: EncodingFormat, length: u32) -> Result<Vec<u8>, Box<dyn Error>> {
        let mut record = MseedRecord::new()
            .with_nslc("CI", "AAA", "", "HNZ")
            .with_start_time(NanoTime {
                year: 2017,
                day: 10,
                hour: 0,
                minute: 0,
                second: 0,
                nanosecond: 0,
            })
            .with_sample_rate(100.0)
            .with_encoding(encoding)
            .with_samples(Samples::Int((0..200).collect()))
            .with_record_length(length)
            .with_clock_locked(true)
            .with_timing_quality(95);
        record.byte_order = ByteOrder::Big;
        Ok(encode(&record)?)
    }

    #[test]
    fn only_the_two_exact_registered_profiles_are_admitted() -> Result<(), Box<dyn Error>> {
        let steim = inspect_miniseed_profile(
            &record(EncodingFormat::Steim2, 512)?,
            MiniSeedLimits::default(),
        )?;
        let int16 = inspect_miniseed_profile(
            &record(EncodingFormat::Int16, 512)?,
            MiniSeedLimits::default(),
        )?;
        let wrong_framing = inspect_miniseed_profile(
            &record(EncodingFormat::Int16, 1_024)?,
            MiniSeedLimits::default(),
        )?;
        assert_eq!(classify_profile(&steim), Ok(STEIM2_PROFILE_ID));
        assert_eq!(classify_profile(&int16), Ok(INT16_PROFILE_ID));
        assert_eq!(
            classify_profile(&wrong_framing),
            Err("unqualified_profile_fields")
        );
        assert_eq!(inspection_fdsn(&steim), "CI.AAA.--.HNZ");

        let mut other_semantic_flags = record(EncodingFormat::Int16, 512)?;
        other_semantic_flags[36] = 0x01;
        other_semantic_flags[37] = 0x30;
        let other_semantic_flags =
            inspect_miniseed_profile(&other_semantic_flags, MiniSeedLimits::default())?;
        assert_eq!(
            classify_profile(&other_semantic_flags),
            Ok(INT16_PROFILE_ID)
        );

        let mut correction_applied = record(EncodingFormat::Int16, 512)?;
        correction_applied[36] = 0x02;
        let correction_applied =
            inspect_miniseed_profile(&correction_applied, MiniSeedLimits::default())?;
        assert_eq!(
            classify_profile(&correction_applied),
            Err("unqualified_profile_fields")
        );

        let mut unlocked = record(EncodingFormat::Int16, 512)?;
        unlocked[37] = 0;
        let unlocked = inspect_miniseed_profile(&unlocked, MiniSeedLimits::default())?;
        assert_eq!(
            classify_profile(&unlocked),
            Err("unqualified_profile_fields")
        );
        Ok(())
    }

    #[test]
    fn summary_hash_changes_with_the_registered_profile_rows() -> Result<(), Box<dyn Error>> {
        let row = ProfileHashRow {
            station_id: "AAA".to_owned(),
            interval_id: "window_01".to_owned(),
            fdsn: "CI.AAA.--.HNZ".to_owned(),
            object_sha256: "1".repeat(64),
            archive_record_ordinal: 0,
            record_offset_bytes: 0,
            record_sha256: "2".repeat(64),
            profile_id: STEIM2_PROFILE_ID,
            record_length_bytes: 512,
            start_time_unix_nanos: 1,
            expected_next_sample_time_unix_nanos: 2,
            sample_count: 100,
            timing_quality_percent: 95,
            activity_flags: 0,
            io_clock_flags: 0x20,
            data_quality_flags: 0,
        };
        let first = domain_hash(PROFILE_ROWS_HASH_DOMAIN, &[row.hash_row()])?;
        let mut changed = row;
        changed.record_offset_bytes = 512;
        assert_ne!(
            first,
            domain_hash(PROFILE_ROWS_HASH_DOMAIN, &[changed.hash_row()])?
        );
        Ok(())
    }
}
