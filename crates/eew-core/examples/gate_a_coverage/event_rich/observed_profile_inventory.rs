//! EXP-0015 bounded observed miniSEED header-profile inventory.
//!
//! This command is deliberately narrower than a decoder. It hashes complete
//! records and calls the existing strict header inspector, but it never calls
//! the sample decoder, parses StationXML or catalogs, or emits sample values.

use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fs,
    path::{Path, PathBuf},
};

use eew_core::{ArchiveRecordWalker, find_repository_root};
use eew_domain::ContentHash;
use eew_ingest::{
    MINISEED_PROFILE_INSPECTION_IDENTITY, MiniSeedByteOrder, MiniSeedEncoding, MiniSeedLimits,
    MiniSeedProfileInspection, MiniSeedVersion, inspect_miniseed_profile,
    normalized_miniseed_header_profile_sha256,
};
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::{
    ConfiguredRole, EventRichConfiguration, PROVIDER_ID, load_configuration,
    read_event_rich_object, validate_sha256, verify_event_rich_receipt, write_result_to_path,
};

pub(super) const REGISTRATION_SHA256: &str =
    "252b9ac23859ca6694da774d8aea14b94502375ac66eb63f28617de928262bed";
const OUTPUT_SCHEMA: &str = "eew.exp0015-observed-miniseed-header-profile-inventory/1";
const INVENTORY_IDENTITY: &str = "eew-core/exp0015-observed-miniseed-header-profile-inventory/1";
const OUTPUT_ENVIRONMENT: &str = "EEW_GATE_A_EXP0015_PROFILE_INVENTORY_PATH";
const EVIDENCE_CLASS: &str = concat!(
    "registered_historical_corpus_identity_and_header_profile_inventory_",
    "without_sample_decode_or_latency_claim"
);
#[cfg(test)]
const SIGNATURE_HASH_DOMAIN: &[u8] = b"eew-exp0015-normalized-header-profile-v1\0";
const RECORD_ROWS_HASH_DOMAIN: &[u8] = b"eew-exp0015-header-profile-record-rows-v1\0";
const FAILURE_ROWS_HASH_DOMAIN: &[u8] = b"eew-exp0015-header-profile-failure-rows-v1\0";
const OBJECT_SUMMARIES_HASH_DOMAIN: &[u8] = b"eew-exp0015-header-profile-object-summaries-v1\0";
const INVENTORY_SUMMARY_HASH_DOMAIN: &[u8] = b"eew-exp0015-header-profile-inventory-v1\0";
const MAX_OUTPUT_BYTES: usize = 16 * 1_048_576;
const MAX_SIGNATURES: usize = 4_096;
const MAX_RETAINED_FAILURES: usize = 16;
const EXPECTED_OBJECTS: usize = 10;
const EXPECTED_RECORDS: u64 = 197_683;

#[derive(Clone, Debug)]
struct InventorySpec {
    expected_objects: usize,
    expected_records: u64,
    expected_stream_records: BTreeMap<String, u64>,
    maximum_signatures: usize,
    maximum_output_bytes: usize,
}

impl InventorySpec {
    fn registered() -> Self {
        Self {
            expected_objects: EXPECTED_OBJECTS,
            expected_records: EXPECTED_RECORDS,
            expected_stream_records: BTreeMap::from([
                ("CI.GSC.--.HNZ".to_owned(), 65_787),
                ("CI.PASC.00.HHZ".to_owned(), 131_896),
            ]),
            maximum_signatures: MAX_SIGNATURES,
            maximum_output_bytes: MAX_OUTPUT_BYTES,
        }
    }
}

#[derive(Clone, Debug)]
struct InputDescriptor {
    station_rank: usize,
    interval_rank: usize,
    station_id: String,
    interval_id: String,
    fdsn: String,
    object_key: String,
    object_sha256: String,
}

impl InputDescriptor {
    fn sort_key(&self) -> (usize, usize, &str, &str) {
        (
            self.station_rank,
            self.interval_rank,
            self.fdsn.as_str(),
            self.object_sha256.as_str(),
        )
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
struct NormalizedHeaderFields {
    mini_seed_version: MiniSeedVersion,
    data_quality_indicator: Option<char>,
    encoding: MiniSeedEncoding,
    encoding_code: u8,
    byte_order: MiniSeedByteOrder,
    record_length_bytes: usize,
    wire_sample_rate: f64,
    effective_sample_rate_hz: f64,
    applied_time_correction_nanos: i64,
    mini_seed_2: Option<eew_ingest::MiniSeed2ProfileFields>,
    activity_flags: u8,
    io_clock_flags: u8,
    data_quality_flags: u8,
    v3_flags: u8,
    publication_version: Option<u8>,
    extra_headers_present: bool,
}

impl NormalizedHeaderFields {
    fn from_inspection(value: &MiniSeedProfileInspection) -> Self {
        Self {
            mini_seed_version: value.version,
            data_quality_indicator: value.data_quality_indicator,
            encoding: value.encoding,
            encoding_code: encoding_code(value.encoding),
            byte_order: value.byte_order,
            record_length_bytes: value.record_length_bytes,
            wire_sample_rate: value.wire_sample_rate,
            effective_sample_rate_hz: value.effective_sample_rate_hz,
            applied_time_correction_nanos: value.applied_time_correction_nanos,
            mini_seed_2: value.mini_seed_2.clone(),
            activity_flags: value.timing_quality.activity_flags,
            io_clock_flags: value.timing_quality.io_clock_flags,
            data_quality_flags: value.timing_quality.data_quality_flags,
            v3_flags: value.timing_quality.v3_flags,
            publication_version: value.publication_version,
            extra_headers_present: value.extra_headers_sha256.is_some(),
        }
    }
}

pub(super) fn normalized_signature_id(
    inspection: &MiniSeedProfileInspection,
) -> Result<String, Box<dyn Error>> {
    Ok(normalized_miniseed_header_profile_sha256(inspection)?.to_hex())
}

const fn encoding_code(value: MiniSeedEncoding) -> u8 {
    match value {
        MiniSeedEncoding::Int16 => 1,
        MiniSeedEncoding::Int32 => 3,
        MiniSeedEncoding::Float32 => 4,
        MiniSeedEncoding::Float64 => 5,
        MiniSeedEncoding::Steim1 => 10,
        MiniSeedEncoding::Steim2 => 11,
    }
}

#[derive(Clone, Debug, Serialize)]
struct ScopeCount {
    station_id: String,
    interval_id: String,
    fdsn: String,
    record_count: u64,
}

#[derive(Clone, Debug, Default, Serialize)]
struct UnsignedHistogram {
    minimum: Option<u64>,
    maximum: Option<u64>,
    histogram: BTreeMap<String, u64>,
}

impl UnsignedHistogram {
    fn observe(&mut self, value: u64) -> Result<(), Box<dyn Error>> {
        self.minimum = Some(self.minimum.map_or(value, |current| current.min(value)));
        self.maximum = Some(self.maximum.map_or(value, |current| current.max(value)));
        increment(&mut self.histogram, value.to_string(), "histogram count")
    }
}

#[derive(Clone, Debug, Default, Serialize)]
struct OptionalSignedHistogram {
    present_count: u64,
    missing_count: u64,
    minimum: Option<i64>,
    maximum: Option<i64>,
    histogram: BTreeMap<String, u64>,
}

impl OptionalSignedHistogram {
    fn observe(&mut self, value: Option<i64>) -> Result<(), Box<dyn Error>> {
        match value {
            Some(value) => {
                self.present_count = self
                    .present_count
                    .checked_add(1)
                    .ok_or("EXP-0015 present-count overflow")?;
                self.minimum = Some(self.minimum.map_or(value, |current| current.min(value)));
                self.maximum = Some(self.maximum.map_or(value, |current| current.max(value)));
                increment(&mut self.histogram, value.to_string(), "histogram count")
            }
            None => {
                self.missing_count = self
                    .missing_count
                    .checked_add(1)
                    .ok_or("EXP-0015 missing-count overflow")?;
                Ok(())
            }
        }
    }
}

#[derive(Clone, Debug, Default, Serialize)]
struct RawFlagFrequencies {
    activity_flags: BTreeMap<String, u64>,
    io_clock_flags: BTreeMap<String, u64>,
    data_quality_flags: BTreeMap<String, u64>,
    v3_flags: BTreeMap<String, u64>,
}

impl RawFlagFrequencies {
    fn observe(&mut self, inspection: &MiniSeedProfileInspection) -> Result<(), Box<dyn Error>> {
        let timing = inspection.timing_quality;
        increment(
            &mut self.activity_flags,
            format!("0x{:02x}", timing.activity_flags),
            "activity-flag count",
        )?;
        increment(
            &mut self.io_clock_flags,
            format!("0x{:02x}", timing.io_clock_flags),
            "I/O-clock-flag count",
        )?;
        increment(
            &mut self.data_quality_flags,
            format!("0x{:02x}", timing.data_quality_flags),
            "data-quality-flag count",
        )?;
        increment(
            &mut self.v3_flags,
            format!("0x{:02x}", timing.v3_flags),
            "v3-flag count",
        )
    }
}

#[derive(Clone, Debug)]
struct SignatureAccumulator {
    normalized_header_fields: NormalizedHeaderFields,
    record_count: u64,
    scope_counts: BTreeMap<(String, String, String), u64>,
    sample_count: UnsignedHistogram,
    timing_quality: OptionalSignedHistogram,
    frame_count: OptionalSignedHistogram,
    microsecond_correction: OptionalSignedHistogram,
    raw_flag_frequencies: RawFlagFrequencies,
}

impl SignatureAccumulator {
    fn new(normalized_header_fields: NormalizedHeaderFields) -> Self {
        Self {
            normalized_header_fields,
            record_count: 0,
            scope_counts: BTreeMap::new(),
            sample_count: UnsignedHistogram::default(),
            timing_quality: OptionalSignedHistogram::default(),
            frame_count: OptionalSignedHistogram::default(),
            microsecond_correction: OptionalSignedHistogram::default(),
            raw_flag_frequencies: RawFlagFrequencies::default(),
        }
    }

    fn observe(
        &mut self,
        descriptor: &InputDescriptor,
        inspection: &MiniSeedProfileInspection,
    ) -> Result<(), Box<dyn Error>> {
        self.record_count = self
            .record_count
            .checked_add(1)
            .ok_or("EXP-0015 signature record-count overflow")?;
        increment(
            &mut self.scope_counts,
            (
                descriptor.station_id.clone(),
                descriptor.interval_id.clone(),
                descriptor.fdsn.clone(),
            ),
            "scope count",
        )?;
        self.sample_count
            .observe(u64::try_from(inspection.sample_count)?)?;
        self.timing_quality.observe(
            inspection
                .timing_quality
                .timing_quality_percent
                .map(i64::from),
        )?;
        self.frame_count.observe(
            inspection
                .timing_quality
                .blockette_1001_frame_count
                .map(i64::from),
        )?;
        self.microsecond_correction.observe(
            inspection
                .mini_seed_2
                .as_ref()
                .and_then(|fields| fields.blockette_1001_microsecond_correction)
                .map(i64::from),
        )?;
        self.raw_flag_frequencies.observe(inspection)
    }

    fn finish(self, signature_id: String) -> ProfileSignature {
        let counts_by_stream_and_interval = self
            .scope_counts
            .into_iter()
            .map(
                |((station_id, interval_id, fdsn), record_count)| ScopeCount {
                    station_id,
                    interval_id,
                    fdsn,
                    record_count,
                },
            )
            .collect();
        ProfileSignature {
            signature_id,
            normalized_header_fields: self.normalized_header_fields,
            record_count: self.record_count,
            counts_by_stream_and_interval,
            sample_count: self.sample_count,
            timing_quality: self.timing_quality,
            frame_count: self.frame_count,
            microsecond_correction: self.microsecond_correction,
            raw_flag_frequencies: self.raw_flag_frequencies,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
struct ProfileSignature {
    signature_id: String,
    normalized_header_fields: NormalizedHeaderFields,
    record_count: u64,
    counts_by_stream_and_interval: Vec<ScopeCount>,
    sample_count: UnsignedHistogram,
    timing_quality: OptionalSignedHistogram,
    frame_count: OptionalSignedHistogram,
    microsecond_correction: OptionalSignedHistogram,
    raw_flag_frequencies: RawFlagFrequencies,
}

#[derive(Clone, Debug, Serialize)]
struct InventoryFailure {
    station_id: Option<String>,
    interval_id: Option<String>,
    fdsn: Option<String>,
    object_sha256: Option<String>,
    archive_record_ordinal: Option<u64>,
    record_sha256: Option<String>,
    reason: &'static str,
}

#[derive(Clone, Debug, Serialize)]
struct ObjectSummary {
    station_id: String,
    interval_id: String,
    fdsn: String,
    object_sha256: String,
    object_bytes: usize,
    records_inspected: u64,
    records_assigned: u64,
    first_record_start_unix_nanos: Option<i64>,
    last_record_end_exclusive_unix_nanos: Option<i64>,
    retained_signature_counts: BTreeMap<String, u64>,
    signature_records_omitted_due_to_limit: u64,
    record_rows_sha256: String,
    failures: u64,
}

impl ObjectSummary {
    fn hash_row(&self) -> serde_json::Value {
        serde_json::json!([
            self.station_id,
            self.interval_id,
            self.fdsn,
            self.object_sha256,
            self.object_bytes,
            self.records_inspected,
            self.records_assigned,
            self.first_record_start_unix_nanos,
            self.last_record_end_exclusive_unix_nanos,
            self.retained_signature_counts,
            self.signature_records_omitted_due_to_limit,
            self.record_rows_sha256,
            self.failures,
        ])
    }
}

#[derive(Clone, Debug, Serialize)]
struct StreamRecordCount {
    fdsn: String,
    expected_records: u64,
    inspected_records: u64,
}

#[derive(Clone, Debug, Serialize)]
struct InventoryScope {
    selected_waveform_objects_expected: usize,
    selected_waveform_objects_observed: usize,
    selected_records_expected: u64,
    selected_records_inspected: u64,
    stream_record_counts: Vec<StreamRecordCount>,
    all_streams_intervals_and_records_required: bool,
}

#[derive(Clone, Debug, Serialize)]
struct ClaimLimits {
    raw_record_bytes_emitted: bool,
    sample_values_emitted: bool,
    sample_decoder_invocations: u64,
    stationxml_reads: u64,
    catalog_reads: u64,
    private_paths_emitted: bool,
    profile_qualified_by_inventory: bool,
    natural_waveform_suitability: bool,
    dsp_gate_a_or_c1: bool,
    detector_or_picker_selection: bool,
    captured_or_modeled_latency: bool,
    warning_capability: bool,
    operational_qualification: bool,
}

#[derive(Clone, Debug, Serialize)]
struct InventoryCore {
    schema_version: &'static str,
    inventory_identity: &'static str,
    inspection_identity: &'static str,
    parser_identity: &'static str,
    evidence_class: &'static str,
    experiment_id: &'static str,
    exp0015_registration_sha256: String,
    configuration_sha256: String,
    receipt_sha256: String,
    provider_id: &'static str,
    scope: InventoryScope,
    profile_signatures: Vec<ProfileSignature>,
    profile_signatures_omitted_due_to_output_cap: u64,
    signature_records_omitted_due_to_limit: u64,
    object_summaries: Vec<ObjectSummary>,
    object_summaries_sha256: String,
    record_rows_sha256: String,
    records_inspected: u64,
    records_assigned_exactly_once: bool,
    retained_failures: Vec<InventoryFailure>,
    unretained_failure_count: u64,
    failures_sha256: String,
    verdict: &'static str,
    claim_limits: ClaimLimits,
    #[serde(skip)]
    failure_rows_hash_state: StreamingDomainHash,
}

#[derive(Debug, Serialize)]
struct InventoryDocument {
    #[serde(flatten)]
    core: InventoryCore,
    deterministic_summary_sha256: String,
}

#[derive(Clone, Debug)]
struct StreamingDomainHash {
    hasher: Sha256,
}

impl StreamingDomainHash {
    fn new(domain: &[u8]) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(domain);
        Self { hasher }
    }

    fn update<T: Serialize>(&mut self, value: &T) -> Result<(), Box<dyn Error>> {
        let encoded = serde_json::to_vec(value)?;
        self.hasher
            .update(u64::try_from(encoded.len())?.to_be_bytes());
        self.hasher.update(encoded);
        Ok(())
    }

    fn finish(&self) -> String {
        ContentHash::from_bytes(self.hasher.clone().finalize().into()).to_hex()
    }
}

struct InventoryBuilder {
    spec: InventorySpec,
    signatures: BTreeMap<String, SignatureAccumulator>,
    object_summaries: Vec<ObjectSummary>,
    record_rows_hash: StreamingDomainHash,
    stream_records: BTreeMap<String, u64>,
    records_inspected: u64,
    records_assigned: u64,
    signature_records_omitted_due_to_limit: u64,
    retained_failures: Vec<InventoryFailure>,
    total_failures: u64,
    failure_rows_hash: StreamingDomainHash,
}

impl InventoryBuilder {
    fn new(spec: InventorySpec) -> Self {
        Self {
            spec,
            signatures: BTreeMap::new(),
            object_summaries: Vec::new(),
            record_rows_hash: StreamingDomainHash::new(RECORD_ROWS_HASH_DOMAIN),
            stream_records: BTreeMap::new(),
            records_inspected: 0,
            records_assigned: 0,
            signature_records_omitted_due_to_limit: 0,
            retained_failures: Vec::new(),
            total_failures: 0,
            failure_rows_hash: StreamingDomainHash::new(FAILURE_ROWS_HASH_DOMAIN),
        }
    }

    fn inspect_object(
        &mut self,
        descriptor: &InputDescriptor,
        bytes: &[u8],
    ) -> Result<(), Box<dyn Error>> {
        let mut walker = ArchiveRecordWalker::new(bytes);
        let mut offset = 0_usize;
        let mut records_inspected = 0_u64;
        let mut records_assigned = 0_u64;
        let mut first_start: Option<i64> = None;
        let mut last_end: Option<i64> = None;
        let mut previous_start: Option<i64> = None;
        let mut signature_counts = BTreeMap::new();
        let mut omitted_signature_records = 0_u64;
        let mut failures = 0_u64;
        let mut object_rows_hash = StreamingDomainHash::new(RECORD_ROWS_HASH_DOMAIN);
        while let Some(next) = walker.next_record() {
            let (ordinal, record_bytes) = match next {
                Ok(value) => value,
                Err(_) => {
                    self.retain_failure(
                        InventoryFailure {
                            station_id: Some(descriptor.station_id.clone()),
                            interval_id: Some(descriptor.interval_id.clone()),
                            fdsn: Some(descriptor.fdsn.clone()),
                            object_sha256: Some(descriptor.object_sha256.clone()),
                            archive_record_ordinal: None,
                            record_sha256: None,
                            reason: "record_framing_rejected",
                        },
                        &mut failures,
                    )?;
                    break;
                }
            };
            records_inspected = checked_add(records_inspected, 1, "object record count")?;
            self.records_inspected =
                checked_add(self.records_inspected, 1, "inventory record count")?;
            increment(
                &mut self.stream_records,
                descriptor.fdsn.clone(),
                "stream record count",
            )?;
            let inspection = match inspect_miniseed_profile(record_bytes, MiniSeedLimits::default())
            {
                Ok(value) => value,
                Err(_) => {
                    self.retain_failure(
                        InventoryFailure {
                            station_id: Some(descriptor.station_id.clone()),
                            interval_id: Some(descriptor.interval_id.clone()),
                            fdsn: Some(descriptor.fdsn.clone()),
                            object_sha256: Some(descriptor.object_sha256.clone()),
                            archive_record_ordinal: Some(ordinal),
                            record_sha256: Some(super::sha256_hex(record_bytes)),
                            reason: "strict_header_inspection_rejected",
                        },
                        &mut failures,
                    )?;
                    offset = checked_add_usize(offset, record_bytes.len(), "record offset")?;
                    continue;
                }
            };
            if inspection_fdsn(&inspection) != descriptor.fdsn {
                self.retain_failure(
                    InventoryFailure {
                        station_id: Some(descriptor.station_id.clone()),
                        interval_id: Some(descriptor.interval_id.clone()),
                        fdsn: Some(descriptor.fdsn.clone()),
                        object_sha256: Some(descriptor.object_sha256.clone()),
                        archive_record_ordinal: Some(ordinal),
                        record_sha256: Some(inspection.raw_sha256.to_hex()),
                        reason: "stream_identity_mismatch",
                    },
                    &mut failures,
                )?;
                offset = checked_add_usize(offset, record_bytes.len(), "record offset")?;
                continue;
            }
            let record_start = inspection.start_time_utc.unix_nanos();
            if previous_start.is_some_and(|previous| record_start <= previous) {
                self.retain_failure(
                    InventoryFailure {
                        station_id: Some(descriptor.station_id.clone()),
                        interval_id: Some(descriptor.interval_id.clone()),
                        fdsn: Some(descriptor.fdsn.clone()),
                        object_sha256: Some(descriptor.object_sha256.clone()),
                        archive_record_ordinal: Some(ordinal),
                        record_sha256: Some(inspection.raw_sha256.to_hex()),
                        reason: "record_start_not_strictly_increasing",
                    },
                    &mut failures,
                )?;
                offset = checked_add_usize(offset, record_bytes.len(), "record offset")?;
                continue;
            }
            previous_start = Some(record_start);
            let normalized = NormalizedHeaderFields::from_inspection(&inspection);
            let signature_id = normalized_signature_id(&inspection)?;
            let row = serde_json::json!([
                descriptor.station_id,
                descriptor.interval_id,
                descriptor.fdsn,
                descriptor.object_sha256,
                ordinal,
                offset,
                inspection.raw_sha256.to_hex(),
                signature_id,
                inspection.record_length_bytes,
                inspection.sample_count,
                inspection.start_time_utc.unix_nanos(),
                inspection.expected_next_sample_time_utc.unix_nanos(),
            ]);
            self.record_rows_hash.update(&row)?;
            object_rows_hash.update(&row)?;
            self.records_assigned = checked_add(self.records_assigned, 1, "assigned record count")?;
            records_assigned = checked_add(records_assigned, 1, "assigned object record count")?;
            first_start = Some(first_start.map_or(record_start, |value| value.min(record_start)));
            let record_end = inspection.expected_next_sample_time_utc.unix_nanos();
            last_end = Some(last_end.map_or(record_end, |value| value.max(record_end)));
            if let Some(signature) = self.signatures.get_mut(&signature_id) {
                if signature.normalized_header_fields != normalized {
                    return Err("EXP-0015 normalized profile hash collision".into());
                }
                signature.observe(descriptor, &inspection)?;
                increment(
                    &mut signature_counts,
                    signature_id,
                    "object signature count",
                )?;
            } else if self.signatures.len() < self.spec.maximum_signatures {
                let mut signature = SignatureAccumulator::new(normalized);
                signature.observe(descriptor, &inspection)?;
                self.signatures.insert(signature_id.clone(), signature);
                increment(
                    &mut signature_counts,
                    signature_id,
                    "object signature count",
                )?;
            } else {
                omitted_signature_records = checked_add(
                    omitted_signature_records,
                    1,
                    "object omitted-signature count",
                )?;
                self.signature_records_omitted_due_to_limit = checked_add(
                    self.signature_records_omitted_due_to_limit,
                    1,
                    "inventory omitted-signature count",
                )?;
                self.retain_failure(
                    InventoryFailure {
                        station_id: Some(descriptor.station_id.clone()),
                        interval_id: Some(descriptor.interval_id.clone()),
                        fdsn: Some(descriptor.fdsn.clone()),
                        object_sha256: Some(descriptor.object_sha256.clone()),
                        archive_record_ordinal: Some(ordinal),
                        record_sha256: Some(inspection.raw_sha256.to_hex()),
                        reason: "normalized_signature_limit_exceeded",
                    },
                    &mut failures,
                )?;
            }
            offset = checked_add_usize(offset, record_bytes.len(), "record offset")?;
        }
        if offset != bytes.len() {
            self.retain_failure(
                InventoryFailure {
                    station_id: Some(descriptor.station_id.clone()),
                    interval_id: Some(descriptor.interval_id.clone()),
                    fdsn: Some(descriptor.fdsn.clone()),
                    object_sha256: Some(descriptor.object_sha256.clone()),
                    archive_record_ordinal: None,
                    record_sha256: None,
                    reason: "object_record_walk_incomplete",
                },
                &mut failures,
            )?;
        }
        self.object_summaries.push(ObjectSummary {
            station_id: descriptor.station_id.clone(),
            interval_id: descriptor.interval_id.clone(),
            fdsn: descriptor.fdsn.clone(),
            object_sha256: descriptor.object_sha256.clone(),
            object_bytes: bytes.len(),
            records_inspected,
            records_assigned,
            first_record_start_unix_nanos: first_start,
            last_record_end_exclusive_unix_nanos: last_end,
            retained_signature_counts: signature_counts,
            signature_records_omitted_due_to_limit: omitted_signature_records,
            record_rows_sha256: object_rows_hash.finish(),
            failures,
        });
        Ok(())
    }

    fn retain_failure(
        &mut self,
        failure: InventoryFailure,
        object_failures: &mut u64,
    ) -> Result<(), Box<dyn Error>> {
        self.failure_rows_hash.update(&failure)?;
        self.total_failures = checked_add(self.total_failures, 1, "inventory failure count")?;
        *object_failures = checked_add(*object_failures, 1, "object failure count")?;
        if self.retained_failures.len() < MAX_RETAINED_FAILURES {
            self.retained_failures.push(failure);
        }
        Ok(())
    }

    fn finish(
        self,
        configuration_sha256: String,
        receipt_sha256: String,
        registration_sha256: String,
    ) -> Result<InventoryCore, Box<dyn Error>> {
        let object_count_matches = self.object_summaries.len() == self.spec.expected_objects;
        let record_count_matches = self.records_inspected == self.spec.expected_records;
        let assigned_exactly_once = self.records_assigned == self.records_inspected
            && self.signature_records_omitted_due_to_limit == 0;
        let stream_counts_match = self.stream_records == self.spec.expected_stream_records;
        let verdict = if object_count_matches
            && record_count_matches
            && assigned_exactly_once
            && stream_counts_match
            && self.total_failures == 0
        {
            "pass"
        } else {
            "insufficient_evidence"
        };
        let stream_record_counts = self
            .spec
            .expected_stream_records
            .iter()
            .map(|(fdsn, expected_records)| StreamRecordCount {
                fdsn: fdsn.clone(),
                expected_records: *expected_records,
                inspected_records: self.stream_records.get(fdsn).copied().unwrap_or_default(),
            })
            .collect();
        let object_summaries_sha256 = domain_hash(
            OBJECT_SUMMARIES_HASH_DOMAIN,
            &self
                .object_summaries
                .iter()
                .map(ObjectSummary::hash_row)
                .collect::<Vec<_>>(),
        )?;
        let profile_signatures = self
            .signatures
            .into_iter()
            .map(|(signature_id, value)| value.finish(signature_id))
            .collect();
        let retained_failure_count = u64::try_from(self.retained_failures.len())?;
        let failures_sha256 = self.failure_rows_hash.finish();
        Ok(InventoryCore {
            schema_version: OUTPUT_SCHEMA,
            inventory_identity: INVENTORY_IDENTITY,
            inspection_identity: MINISEED_PROFILE_INSPECTION_IDENTITY,
            parser_identity: "miniseed-rs/0.2.1+eew-preflight/1",
            evidence_class: EVIDENCE_CLASS,
            experiment_id: "EXP-0015",
            exp0015_registration_sha256: registration_sha256,
            configuration_sha256,
            receipt_sha256,
            provider_id: PROVIDER_ID,
            scope: InventoryScope {
                selected_waveform_objects_expected: self.spec.expected_objects,
                selected_waveform_objects_observed: self.object_summaries.len(),
                selected_records_expected: self.spec.expected_records,
                selected_records_inspected: self.records_inspected,
                stream_record_counts,
                all_streams_intervals_and_records_required: true,
            },
            profile_signatures,
            profile_signatures_omitted_due_to_output_cap: 0,
            signature_records_omitted_due_to_limit: self.signature_records_omitted_due_to_limit,
            object_summaries: self.object_summaries,
            object_summaries_sha256,
            record_rows_sha256: self.record_rows_hash.finish(),
            records_inspected: self.records_inspected,
            records_assigned_exactly_once: assigned_exactly_once,
            retained_failures: self.retained_failures,
            unretained_failure_count: self.total_failures.saturating_sub(retained_failure_count),
            failures_sha256,
            verdict,
            claim_limits: ClaimLimits {
                raw_record_bytes_emitted: false,
                sample_values_emitted: false,
                sample_decoder_invocations: 0,
                stationxml_reads: 0,
                catalog_reads: 0,
                private_paths_emitted: false,
                profile_qualified_by_inventory: false,
                natural_waveform_suitability: false,
                dsp_gate_a_or_c1: false,
                detector_or_picker_selection: false,
                captured_or_modeled_latency: false,
                warning_capability: false,
                operational_qualification: false,
            },
            failure_rows_hash_state: self.failure_rows_hash,
        })
    }
}

pub(super) fn export(arguments: impl Iterator<Item = String>) -> Result<(), Box<dyn Error>> {
    let output = std::env::var_os(OUTPUT_ENVIRONMENT)
        .map(PathBuf::from)
        .ok_or_else(|| format!("{OUTPUT_ENVIRONMENT} is required"))?;
    require_fresh_output_path(&output)?;
    let json = build_inventory(arguments)?;
    write_result_to_path(&output, &json)
}

fn build_inventory(arguments: impl Iterator<Item = String>) -> Result<Vec<u8>, Box<dyn Error>> {
    let fields = arguments.collect::<Vec<_>>();
    if fields.len() != 5 {
        return Err(concat!(
            "usage: gate_a_coverage ",
            "event-rich-exp0015-observed-miniseed-header-profile-inventory ",
            "<private-object-root> <private-acquisition-receipt> ",
            "<run-configuration-json> <run-configuration-sha256> ",
            "<exp0015-registration-sha256>"
        )
        .into());
    }
    let root = PathBuf::from(&fields[0]).canonicalize()?;
    if !root.is_dir() || find_repository_root(&root).is_some() {
        return Err("EXP-0015 object root must be an outside-Git directory".into());
    }
    let receipt_path = PathBuf::from(&fields[1]);
    let configuration_path = PathBuf::from(&fields[2]);
    let expected_configuration_sha256 = &fields[3];
    let registration_sha256 = &fields[4];
    validate_sha256(registration_sha256)?;
    if registration_sha256 != REGISTRATION_SHA256 {
        return Err("EXP-0015 registration hash is not the frozen identity".into());
    }
    let (configuration, configuration_sha256) =
        load_configuration(&configuration_path, expected_configuration_sha256)?;
    let receipt = verify_event_rich_receipt(&receipt_path, &configuration)?;
    let mut descriptors = selected_descriptors(&configuration)?;
    descriptors.sort_by(|left, right| left.sort_key().cmp(&right.sort_key()));
    let spec = InventorySpec::registered();
    let mut builder = InventoryBuilder::new(spec.clone());
    for descriptor in &descriptors {
        let bytes = read_event_rich_object(
            &root,
            &receipt,
            &descriptor.object_key,
            &descriptor.object_sha256,
        )?;
        builder.inspect_object(descriptor, &bytes)?;
    }
    let core = builder.finish(
        configuration_sha256,
        configuration.corpus.acquisition_receipt_sha256,
        registration_sha256.clone(),
    )?;
    encode_bounded(core, spec.maximum_output_bytes)
}

fn selected_descriptors(
    configuration: &EventRichConfiguration,
) -> Result<Vec<InputDescriptor>, Box<dyn Error>> {
    let interval_ranks = configuration
        .intervals
        .iter()
        .enumerate()
        .map(|(index, interval)| (interval.interval_id.as_str(), index))
        .collect::<BTreeMap<_, _>>();
    let expected_intervals = BTreeSet::from([
        "2017_010_0000_0015",
        "2017_011_0000_0015",
        "2017_041_1005_1020",
        "2017_046_0610_0625",
        "2017_073_0501_0516",
    ]);
    if interval_ranks.keys().copied().collect::<BTreeSet<_>>() != expected_intervals {
        return Err("EXP-0015 interval scope changed".into());
    }
    let mut descriptors = Vec::new();
    for (station_rank, station) in configuration.stations.iter().enumerate() {
        let vertical = station
            .streams
            .iter()
            .filter(|stream| stream.role == ConfiguredRole::Vertical)
            .collect::<Vec<_>>();
        if vertical.len() != 1 {
            return Err("EXP-0015 requires one exact vertical stream per station".into());
        }
        let stream = vertical[0];
        if !matches!(stream.fdsn.as_str(), "CI.GSC.--.HNZ" | "CI.PASC.00.HHZ") {
            return Err("EXP-0015 stream scope changed".into());
        }
        for object in &stream.objects {
            let interval_rank = interval_ranks
                .get(object.interval_id.as_str())
                .copied()
                .ok_or("EXP-0015 object has an unregistered interval")?;
            descriptors.push(InputDescriptor {
                station_rank,
                interval_rank,
                station_id: station.station_id.clone(),
                interval_id: object.interval_id.clone(),
                fdsn: stream.fdsn.clone(),
                object_key: object.key.clone(),
                object_sha256: object.content_sha256.clone(),
            });
        }
    }
    if descriptors.len() != EXPECTED_OBJECTS {
        return Err("EXP-0015 selected object count changed".into());
    }
    Ok(descriptors)
}

fn encode_bounded(
    mut core: InventoryCore,
    maximum_output_bytes: usize,
) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut encoded = encode_core(&core)?;
    if encoded.len() <= maximum_output_bytes {
        return Ok(encoded);
    }
    core.profile_signatures_omitted_due_to_output_cap =
        u64::try_from(core.profile_signatures.len())?;
    core.profile_signatures.clear();
    core.records_assigned_exactly_once = false;
    core.verdict = "insufficient_evidence";
    let failure = InventoryFailure {
        station_id: None,
        interval_id: None,
        fdsn: None,
        object_sha256: None,
        archive_record_ordinal: None,
        record_sha256: None,
        reason: "complete_profile_inventory_exceeded_output_cap",
    };
    core.failure_rows_hash_state.update(&failure)?;
    core.failures_sha256 = core.failure_rows_hash_state.finish();
    if core.retained_failures.len() < MAX_RETAINED_FAILURES {
        core.retained_failures.push(failure);
    } else {
        core.unretained_failure_count = core
            .unretained_failure_count
            .checked_add(1)
            .ok_or("EXP-0015 unretained-failure count overflow")?;
    }
    encoded = encode_core(&core)?;
    if encoded.len() > maximum_output_bytes {
        return Err(format!(
            "EXP-0015 bounded failure is {} bytes; maximum is {maximum_output_bytes}",
            encoded.len()
        )
        .into());
    }
    Ok(encoded)
}

fn encode_core(core: &InventoryCore) -> Result<Vec<u8>, Box<dyn Error>> {
    let deterministic_summary_sha256 = domain_hash(INVENTORY_SUMMARY_HASH_DOMAIN, core)?;
    let mut encoded = serde_json::to_vec_pretty(&InventoryDocument {
        core: core.clone(),
        deterministic_summary_sha256,
    })?;
    encoded.push(b'\n');
    Ok(encoded)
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

fn increment<K: Ord>(
    counts: &mut BTreeMap<K, u64>,
    key: K,
    label: &'static str,
) -> Result<(), Box<dyn Error>> {
    let current = counts.get(&key).copied().unwrap_or_default();
    counts.insert(key, current.checked_add(1).ok_or(label)?);
    Ok(())
}

fn checked_add(left: u64, right: u64, label: &'static str) -> Result<u64, Box<dyn Error>> {
    left.checked_add(right).ok_or_else(|| label.into())
}

fn checked_add_usize(
    left: usize,
    right: usize,
    label: &'static str,
) -> Result<usize, Box<dyn Error>> {
    left.checked_add(right).ok_or_else(|| label.into())
}

fn domain_hash<T: Serialize>(domain: &[u8], value: &T) -> Result<String, Box<dyn Error>> {
    let encoded = serde_json::to_vec(value)?;
    let mut hasher = Sha256::new();
    hasher.update(domain);
    hasher.update(encoded);
    Ok(ContentHash::from_bytes(hasher.finalize().into()).to_hex())
}

fn require_fresh_output_path(path: &Path) -> Result<(), Box<dyn Error>> {
    if !path.is_absolute() || path.exists() {
        return Err("EXP-0015 inventory output must be a new absolute path".into());
    }
    let parent = path
        .parent()
        .ok_or("EXP-0015 inventory output has no parent")?
        .canonicalize()?;
    if !parent.is_dir() || find_repository_root(&parent).is_some() {
        return Err("EXP-0015 inventory parent must be outside Git".into());
    }
    if fs::read_dir(&parent)?.next().transpose()?.is_some() {
        return Err("EXP-0015 inventory parent must be freshly empty".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::{
        ConfiguredClaimLimits, ConfiguredCorpus, ConfiguredInterval, ConfiguredStation,
        ConfiguredStream, ConfiguredWaveformObject,
    };
    use super::*;
    use miniseed_rs::{ByteOrder, EncodingFormat, MseedRecord, NanoTime, Samples, encode};

    fn record(
        station: &str,
        encoding: EncodingFormat,
        flags: Option<(u8, u8)>,
    ) -> Result<Vec<u8>, Box<dyn Error>> {
        record_at(station, encoding, flags, 0)
    }

    fn record_at(
        station: &str,
        encoding: EncodingFormat,
        flags: Option<(u8, u8)>,
        second: u8,
    ) -> Result<Vec<u8>, Box<dyn Error>> {
        let mut record = MseedRecord::new()
            .with_nslc("CI", station, "", "HNZ")
            .with_start_time(NanoTime {
                year: 2017,
                day: 10,
                hour: 0,
                minute: 0,
                second,
                nanosecond: 0,
            })
            .with_sample_rate(100.0)
            .with_encoding(encoding)
            .with_samples(Samples::Int((0..120).collect()))
            .with_record_length(512)
            .with_clock_locked(true)
            .with_timing_quality(95);
        record.byte_order = ByteOrder::Big;
        let mut bytes = encode(&record)?;
        if let Some((activity, io_clock)) = flags {
            bytes[36] = activity;
            bytes[37] = io_clock;
        }
        Ok(bytes)
    }

    fn descriptor(
        station_rank: usize,
        interval_rank: usize,
        station: &str,
        fdsn: &str,
        object_sha256: char,
    ) -> InputDescriptor {
        InputDescriptor {
            station_rank,
            interval_rank,
            station_id: station.to_owned(),
            interval_id: format!("interval_{interval_rank}"),
            fdsn: fdsn.to_owned(),
            object_key: format!("object_{object_sha256}"),
            object_sha256: object_sha256.to_string().repeat(64),
        }
    }

    fn test_spec(expected_records: u64, maximum_signatures: usize) -> InventorySpec {
        InventorySpec {
            expected_objects: 2,
            expected_records,
            expected_stream_records: BTreeMap::from([
                ("CI.AAA.--.HNZ".to_owned(), 2),
                ("CI.BBB.--.HNZ".to_owned(), expected_records - 2),
            ]),
            maximum_signatures,
            maximum_output_bytes: MAX_OUTPUT_BYTES,
        }
    }

    fn build_test_core(
        mut objects: Vec<(InputDescriptor, Vec<u8>)>,
        spec: InventorySpec,
    ) -> Result<InventoryCore, Box<dyn Error>> {
        objects.sort_by(|left, right| left.0.sort_key().cmp(&right.0.sort_key()));
        let mut builder = InventoryBuilder::new(spec);
        for (descriptor, bytes) in objects {
            builder.inspect_object(&descriptor, &bytes)?;
        }
        builder.finish(
            "1".repeat(64),
            "2".repeat(64),
            REGISTRATION_SHA256.to_owned(),
        )
    }

    fn profile_signature(bytes: &[u8]) -> Result<String, Box<dyn Error>> {
        let inspection = inspect_miniseed_profile(bytes, MiniSeedLimits::default())?;
        domain_hash(
            SIGNATURE_HASH_DOMAIN,
            &NormalizedHeaderFields::from_inspection(&inspection),
        )
    }

    fn assert_signature_changes_or_inspection_rejects(
        baseline_signature: &str,
        bytes: &[u8],
        mutation: &str,
    ) -> Result<(), Box<dyn Error>> {
        if let Ok(inspection) = inspect_miniseed_profile(bytes, MiniSeedLimits::default()) {
            let changed = domain_hash(
                SIGNATURE_HASH_DOMAIN,
                &NormalizedHeaderFields::from_inspection(&inspection),
            )?;
            assert_ne!(changed, baseline_signature, "mutation {mutation}");
        }
        Ok(())
    }

    fn exact_scope_configuration() -> EventRichConfiguration {
        let interval_ids = [
            "2017_010_0000_0015",
            "2017_011_0000_0015",
            "2017_041_1005_1020",
            "2017_046_0610_0625",
            "2017_073_0501_0516",
        ];
        let intervals = interval_ids
            .iter()
            .enumerate()
            .map(|(index, interval_id)| ConfiguredInterval {
                interval_id: (*interval_id).to_owned(),
                start_unix_nanos: i64::try_from(index).unwrap_or_default(),
                end_exclusive_unix_nanos: i64::try_from(index + 1).unwrap_or_default(),
            })
            .collect();
        let station = |station_id: &str, location: &str, family: &str, marker: char| {
            let objects = interval_ids
                .iter()
                .enumerate()
                .map(|(index, interval_id)| ConfiguredWaveformObject {
                    interval_id: (*interval_id).to_owned(),
                    key: format!("continuous/{station_id}/{index}.ms"),
                    content_sha256: marker.to_string().repeat(64),
                })
                .collect();
            ConfiguredStation {
                station_id: station_id.to_owned(),
                group: format!("CI.{station_id}.{location}.{family}"),
                stationxml_key: format!("stationxml/{station_id}.xml"),
                stationxml_sha256: "3".repeat(64),
                phase_nanos: 0,
                sample_rate_hz: 100,
                streams: vec![ConfiguredStream {
                    fdsn: format!("CI.{station_id}.{location}.{family}Z"),
                    role: ConfiguredRole::Vertical,
                    objects,
                }],
            }
        };
        EventRichConfiguration {
            schema_version: "test".to_owned(),
            runner_identity: "test".to_owned(),
            result_schema: "test".to_owned(),
            evidence_class: "test".to_owned(),
            corpus: ConfiguredCorpus {
                acquisition_receipt_schema: "test".to_owned(),
                acquisition_receipt_sha256: "1".repeat(64),
                metadata_acquisition_receipt_sha256: None,
                manifest_sha256: "2".repeat(64),
                plan_id: "test".to_owned(),
                acquisition_completed_at_utc: "2026-08-31T00:00:00Z".to_owned(),
                metadata_server_receipt_unix_nanos: 0,
            },
            native_sample_rate_hz: 100,
            target_sample_rate_hz: 50,
            candidate_valid_sample_floor_per_station: 30_000,
            frozen_edge_rule: "test".to_owned(),
            maximum_result_bytes: 1,
            intervals,
            stations: vec![
                station("GSC", "--", "HN", 'a'),
                station("PASC", "00", "HH", 'b'),
            ],
            required_runs: Vec::new(),
            claim_limits: ConfiguredClaimLimits {
                detector_threshold_tuning: false,
                detector_or_picker_selection: false,
                protected_comparison: false,
                captured_or_modeled_latency: false,
                warning_time: false,
                warning_capability: false,
                operational_qualification: false,
            },
        }
    }

    #[test]
    fn exact_scope_requires_both_streams_all_intervals_and_ten_objects()
    -> Result<(), Box<dyn Error>> {
        let configuration = exact_scope_configuration();
        let descriptors = selected_descriptors(&configuration)?;
        assert_eq!(descriptors.len(), EXPECTED_OBJECTS);
        assert_eq!(descriptors[0].fdsn, "CI.GSC.--.HNZ");
        assert_eq!(descriptors[9].fdsn, "CI.PASC.00.HHZ");

        let mut changed = configuration;
        changed.intervals.pop();
        assert!(selected_descriptors(&changed).is_err());
        Ok(())
    }

    #[test]
    fn all_records_are_canonicalized_and_assigned_without_sample_decode()
    -> Result<(), Box<dyn Error>> {
        let first = record("AAA", EncodingFormat::Int16, None)?;
        let mut second = record_at("AAA", EncodingFormat::Int16, Some((0x01, 0x30)), 2)?;
        let third = record("BBB", EncodingFormat::Steim2, None)?;
        let mut first_object = first;
        first_object.append(&mut second);
        let objects = vec![
            (descriptor(1, 1, "BBB", "CI.BBB.--.HNZ", 'b'), third),
            (descriptor(0, 0, "AAA", "CI.AAA.--.HNZ", 'a'), first_object),
        ];
        let core = build_test_core(objects.clone(), test_spec(3, 8))?;
        assert_eq!(core.verdict, "pass");
        assert_eq!(core.records_inspected, 3);
        assert!(core.records_assigned_exactly_once);
        assert_eq!(core.profile_signatures.len(), 3);
        assert_eq!(core.claim_limits.sample_decoder_invocations, 0);
        assert_eq!(core.claim_limits.stationxml_reads, 0);
        assert_eq!(core.claim_limits.catalog_reads, 0);
        assert!(!core.claim_limits.sample_values_emitted);

        let reordered = build_test_core(objects.into_iter().rev().collect(), test_spec(3, 8))?;
        assert_eq!(
            domain_hash(INVENTORY_SUMMARY_HASH_DOMAIN, &core)?,
            domain_hash(INVENTORY_SUMMARY_HASH_DOMAIN, &reordered)?
        );
        Ok(())
    }

    #[test]
    fn payload_only_mutation_changes_rows_but_not_header_signature() -> Result<(), Box<dyn Error>> {
        let original = record("AAA", EncodingFormat::Int16, None)?;
        let mut changed = original.clone();
        changed[80] ^= 0x01;
        let original_core = build_test_core(
            vec![
                (descriptor(0, 0, "AAA", "CI.AAA.--.HNZ", 'a'), original),
                (
                    descriptor(1, 0, "BBB", "CI.BBB.--.HNZ", 'b'),
                    record("BBB", EncodingFormat::Int16, None)?,
                ),
            ],
            InventorySpec {
                expected_objects: 2,
                expected_records: 2,
                expected_stream_records: BTreeMap::from([
                    ("CI.AAA.--.HNZ".to_owned(), 1),
                    ("CI.BBB.--.HNZ".to_owned(), 1),
                ]),
                maximum_signatures: 8,
                maximum_output_bytes: MAX_OUTPUT_BYTES,
            },
        )?;
        let changed_core = build_test_core(
            vec![
                (descriptor(0, 0, "AAA", "CI.AAA.--.HNZ", 'a'), changed),
                (
                    descriptor(1, 0, "BBB", "CI.BBB.--.HNZ", 'b'),
                    record("BBB", EncodingFormat::Int16, None)?,
                ),
            ],
            InventorySpec {
                expected_objects: 2,
                expected_records: 2,
                expected_stream_records: BTreeMap::from([
                    ("CI.AAA.--.HNZ".to_owned(), 1),
                    ("CI.BBB.--.HNZ".to_owned(), 1),
                ]),
                maximum_signatures: 8,
                maximum_output_bytes: MAX_OUTPUT_BYTES,
            },
        )?;
        assert_eq!(original_core.profile_signatures.len(), 1);
        assert_eq!(changed_core.profile_signatures.len(), 1);
        assert_eq!(
            original_core.profile_signatures[0].signature_id,
            changed_core.profile_signatures[0].signature_id
        );
        assert_ne!(
            original_core.record_rows_sha256,
            changed_core.record_rows_sha256
        );
        Ok(())
    }

    #[test]
    fn registered_header_mutations_change_signature_or_fail_inspection()
    -> Result<(), Box<dyn Error>> {
        let baseline = record("AAA", EncodingFormat::Int16, None)?;
        let baseline_signature = profile_signature(&baseline)?;
        let single_byte_mutations = [
            ("data_quality_indicator", 6, b'R'),
            ("activity_flags", 36, 0x01),
            ("io_clock_flags", 37, 0x30),
            ("data_quality_flags", 38, 0x01),
            ("blockette_count", 39, 0x01),
            ("encoding", 52, 0x03),
            ("word_order", 53, 0x00),
            ("record_length_exponent", 54, 0x0a),
            ("blockette_1000_reserved", 55, 0x01),
            ("blockette_1001_microsecond_correction", 61, 0x01),
            ("blockette_1001_reserved", 62, 0x01),
        ];
        for (name, offset, value) in single_byte_mutations {
            let mut changed = baseline.clone();
            changed[offset] = value;
            assert_signature_changes_or_inspection_rejects(&baseline_signature, &changed, name)?;
        }
        let multi_byte_mutations = [
            ("sample_rate_factor", 32, 50_i16.to_be_bytes()),
            ("sample_rate_multiplier", 34, 2_i16.to_be_bytes()),
            ("data_offset", 44, 72_u16.to_be_bytes()),
            ("first_blockette_offset", 46, 56_u16.to_be_bytes()),
            ("blockette_type", 56, 1000_u16.to_be_bytes()),
        ];
        for (name, offset, value) in multi_byte_mutations {
            let mut changed = baseline.clone();
            changed[offset..offset + 2].copy_from_slice(&value);
            assert_signature_changes_or_inspection_rejects(&baseline_signature, &changed, name)?;
        }
        let mut correction = baseline;
        correction[40..44].copy_from_slice(&1_i32.to_be_bytes());
        assert_signature_changes_or_inspection_rejects(
            &baseline_signature,
            &correction,
            "time_correction",
        )?;
        Ok(())
    }

    #[test]
    fn omission_duplication_reordering_and_signature_reassignment_fail_closed()
    -> Result<(), Box<dyn Error>> {
        let omission = build_test_core(
            vec![
                (
                    descriptor(0, 0, "AAA", "CI.AAA.--.HNZ", 'a'),
                    record("AAA", EncodingFormat::Int16, None)?,
                ),
                (
                    descriptor(1, 0, "BBB", "CI.BBB.--.HNZ", 'b'),
                    record("BBB", EncodingFormat::Int16, None)?,
                ),
            ],
            test_spec(3, 8),
        )?;
        assert_eq!(omission.verdict, "insufficient_evidence");

        for records in [
            [
                record("AAA", EncodingFormat::Int16, None)?,
                record("AAA", EncodingFormat::Int16, None)?,
            ]
            .concat(),
            [
                record_at("AAA", EncodingFormat::Int16, None, 2)?,
                record("AAA", EncodingFormat::Int16, None)?,
            ]
            .concat(),
        ] {
            let core = build_test_core(
                vec![
                    (descriptor(0, 0, "AAA", "CI.AAA.--.HNZ", 'a'), records),
                    (
                        descriptor(1, 0, "BBB", "CI.BBB.--.HNZ", 'b'),
                        record("BBB", EncodingFormat::Int16, None)?,
                    ),
                ],
                test_spec(3, 8),
            )?;
            assert_eq!(core.verdict, "insufficient_evidence");
            assert!(!core.records_assigned_exactly_once);
            assert!(
                core.retained_failures
                    .iter()
                    .any(|failure| failure.reason == "record_start_not_strictly_increasing")
            );
        }

        let bytes = record("AAA", EncodingFormat::Int16, None)?;
        let inspection = inspect_miniseed_profile(&bytes, MiniSeedLimits::default())?;
        let normalized = NormalizedHeaderFields::from_inspection(&inspection);
        let signature_id = domain_hash(SIGNATURE_HASH_DOMAIN, &normalized)?;
        let mut reassigned = normalized;
        reassigned.activity_flags ^= 0x01;
        let mut builder = InventoryBuilder::new(InventorySpec {
            expected_objects: 1,
            expected_records: 1,
            expected_stream_records: BTreeMap::from([("CI.AAA.--.HNZ".to_owned(), 1)]),
            maximum_signatures: 8,
            maximum_output_bytes: MAX_OUTPUT_BYTES,
        });
        builder
            .signatures
            .insert(signature_id, SignatureAccumulator::new(reassigned));
        let error = builder
            .inspect_object(&descriptor(0, 0, "AAA", "CI.AAA.--.HNZ", 'a'), &bytes)
            .expect_err("signature reassignment must fail closed");
        assert!(error.to_string().contains("hash collision"));
        Ok(())
    }

    #[test]
    fn sample_count_and_timing_quality_are_bounded_profile_distributions()
    -> Result<(), Box<dyn Error>> {
        let first = record("AAA", EncodingFormat::Int16, None)?;
        let mut second = record_at("AAA", EncodingFormat::Int16, None, 2)?;
        second[30..32].copy_from_slice(&100_u16.to_be_bytes());
        second[60] = 90;
        let core = build_test_core(
            vec![(
                descriptor(0, 0, "AAA", "CI.AAA.--.HNZ", 'a'),
                [first, second].concat(),
            )],
            InventorySpec {
                expected_objects: 1,
                expected_records: 2,
                expected_stream_records: BTreeMap::from([("CI.AAA.--.HNZ".to_owned(), 2)]),
                maximum_signatures: 8,
                maximum_output_bytes: MAX_OUTPUT_BYTES,
            },
        )?;
        assert_eq!(core.verdict, "pass");
        assert_eq!(core.profile_signatures.len(), 1);
        let signature = &core.profile_signatures[0];
        assert_eq!(signature.sample_count.minimum, Some(100));
        assert_eq!(signature.sample_count.maximum, Some(120));
        assert_eq!(signature.sample_count.histogram.get("100"), Some(&1));
        assert_eq!(signature.sample_count.histogram.get("120"), Some(&1));
        assert_eq!(signature.timing_quality.minimum, Some(90));
        assert_eq!(signature.timing_quality.maximum, Some(95));
        Ok(())
    }

    #[test]
    fn signature_cap_and_malformed_records_fail_closed() -> Result<(), Box<dyn Error>> {
        let capped = build_test_core(
            vec![
                (
                    descriptor(0, 0, "AAA", "CI.AAA.--.HNZ", 'a'),
                    [
                        record("AAA", EncodingFormat::Int16, None)?,
                        record_at("AAA", EncodingFormat::Steim2, None, 2)?,
                    ]
                    .concat(),
                ),
                (
                    descriptor(1, 0, "BBB", "CI.BBB.--.HNZ", 'b'),
                    record("BBB", EncodingFormat::Int16, None)?,
                ),
            ],
            test_spec(3, 1),
        )?;
        assert_eq!(capped.verdict, "insufficient_evidence");
        assert!(!capped.records_assigned_exactly_once);
        assert!(capped.signature_records_omitted_due_to_limit > 0);

        let malformed = build_test_core(
            vec![
                (
                    descriptor(0, 0, "AAA", "CI.AAA.--.HNZ", 'a'),
                    vec![0_u8; 512],
                ),
                (
                    descriptor(1, 0, "BBB", "CI.BBB.--.HNZ", 'b'),
                    record("BBB", EncodingFormat::Int16, None)?,
                ),
            ],
            InventorySpec {
                expected_objects: 2,
                expected_records: 1,
                expected_stream_records: BTreeMap::from([
                    ("CI.AAA.--.HNZ".to_owned(), 0),
                    ("CI.BBB.--.HNZ".to_owned(), 1),
                ]),
                maximum_signatures: 8,
                maximum_output_bytes: MAX_OUTPUT_BYTES,
            },
        )?;
        assert_eq!(malformed.verdict, "insufficient_evidence");
        assert!(!malformed.retained_failures.is_empty());
        assert_ne!(
            malformed.failures_sha256,
            StreamingDomainHash::new(FAILURE_ROWS_HASH_DOMAIN).finish()
        );
        assert_eq!(malformed.claim_limits.sample_decoder_invocations, 0);
        Ok(())
    }

    #[test]
    fn every_failure_is_hashed_even_after_the_retention_cap() -> Result<(), Box<dyn Error>> {
        let build_duplicates = |count: usize| -> Result<InventoryCore, Box<dyn Error>> {
            let records = (0..count)
                .map(|_| record("AAA", EncodingFormat::Int16, None))
                .collect::<Result<Vec<_>, _>>()?
                .concat();
            build_test_core(
                vec![(descriptor(0, 0, "AAA", "CI.AAA.--.HNZ", 'a'), records)],
                InventorySpec {
                    expected_objects: 1,
                    expected_records: u64::try_from(count)?,
                    expected_stream_records: BTreeMap::from([(
                        "CI.AAA.--.HNZ".to_owned(),
                        u64::try_from(count)?,
                    )]),
                    maximum_signatures: 8,
                    maximum_output_bytes: MAX_OUTPUT_BYTES,
                },
            )
        };
        let seventeen_failures = build_duplicates(MAX_RETAINED_FAILURES + 2)?;
        let eighteen_failures = build_duplicates(MAX_RETAINED_FAILURES + 3)?;
        assert_eq!(
            seventeen_failures.retained_failures.len(),
            MAX_RETAINED_FAILURES
        );
        assert_eq!(seventeen_failures.unretained_failure_count, 1);
        assert_eq!(eighteen_failures.unretained_failure_count, 2);
        assert_ne!(
            seventeen_failures.failures_sha256,
            eighteen_failures.failures_sha256
        );
        Ok(())
    }

    #[test]
    fn repeated_encoding_is_identical_and_forbidden_read_paths_are_absent()
    -> Result<(), Box<dyn Error>> {
        let core = build_test_core(
            vec![
                (
                    descriptor(0, 0, "AAA", "CI.AAA.--.HNZ", 'a'),
                    record("AAA", EncodingFormat::Int16, None)?,
                ),
                (
                    descriptor(1, 0, "BBB", "CI.BBB.--.HNZ", 'b'),
                    record("BBB", EncodingFormat::Steim2, None)?,
                ),
            ],
            test_spec(2, 8),
        )?;
        assert_eq!(encode_core(&core)?, encode_core(&core)?);
        let source = include_str!("observed_profile_inventory.rs");
        for forbidden_call in [
            ["admit_", "miniseed("].concat(),
            ["decode_", "miniseed("].concat(),
            ["read_", "stationxml("].concat(),
            ["load_", "catalog("].concat(),
        ] {
            assert!(!source.contains(&forbidden_call), "{forbidden_call}");
        }
        assert_eq!(core.claim_limits.sample_decoder_invocations, 0);
        assert_eq!(core.claim_limits.stationxml_reads, 0);
        assert_eq!(core.claim_limits.catalog_reads, 0);
        Ok(())
    }

    #[test]
    fn output_is_bounded_and_fresh_parent_is_required() -> Result<(), Box<dyn Error>> {
        let core = build_test_core(
            vec![
                (
                    descriptor(0, 0, "AAA", "CI.AAA.--.HNZ", 'a'),
                    [
                        record("AAA", EncodingFormat::Int16, None)?,
                        record_at("AAA", EncodingFormat::Int16, None, 2)?,
                    ]
                    .concat(),
                ),
                (
                    descriptor(1, 0, "BBB", "CI.BBB.--.HNZ", 'b'),
                    record("BBB", EncodingFormat::Steim2, None)?,
                ),
            ],
            test_spec(3, 8),
        )?;
        let unbounded = encode_core(&core)?;
        let bounded = encode_bounded(core, unbounded.len().saturating_sub(1))?;
        let value: serde_json::Value = serde_json::from_slice(&bounded)?;
        assert_eq!(value["schema_version"], OUTPUT_SCHEMA);
        assert_eq!(value["inventory_identity"], INVENTORY_IDENTITY);
        assert_eq!(value["verdict"], "insufficient_evidence");
        assert_eq!(
            value["deterministic_summary_sha256"].as_str().map(str::len),
            Some(64)
        );
        assert_eq!(
            value["profile_signatures"].as_array().map(Vec::len),
            Some(0)
        );

        let parent = tempfile::tempdir()?;
        let output = parent.path().join("inventory.json");
        require_fresh_output_path(&output)?;
        fs::write(parent.path().join("occupied"), b"x")?;
        assert!(require_fresh_output_path(&output).is_err());
        assert_eq!(REGISTRATION_SHA256.len(), 64);
        Ok(())
    }
}
