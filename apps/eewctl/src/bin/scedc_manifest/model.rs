use serde::{Deserialize, Serialize};

use super::GIB;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PlanStage {
    Smoke,
    GateADevelopment,
}

impl PlanStage {
    pub(crate) const fn limits(self) -> StageLimits {
        match self {
            Self::Smoke => StageLimits {
                max_stations: 2,
                max_days_per_station: 2,
                max_station_days: 4,
                max_waveform_objects: 12,
                max_total_objects: 25,
                max_transfer_bytes: 2 * GIB,
                max_concurrent_s3_gets: 4,
                max_new_s3_requests_per_second: 2,
                max_transient_retries: 3,
            },
            Self::GateADevelopment => StageLimits {
                max_stations: 8,
                max_days_per_station: 30,
                max_station_days: 240,
                max_waveform_objects: 720,
                max_total_objects: 1_000,
                max_transfer_bytes: 40 * GIB,
                max_concurrent_s3_gets: 4,
                max_new_s3_requests_per_second: 2,
                max_transient_retries: 3,
            },
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SplitRole {
    Development,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StageLimits {
    pub(crate) max_stations: usize,
    pub(crate) max_days_per_station: usize,
    pub(crate) max_station_days: u64,
    pub(crate) max_waveform_objects: usize,
    pub(crate) max_total_objects: usize,
    pub(crate) max_transfer_bytes: u64,
    pub(crate) max_concurrent_s3_gets: usize,
    pub(crate) max_new_s3_requests_per_second: u32,
    pub(crate) max_transient_retries: u8,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PlanRequest {
    pub(crate) schema_version: String,
    pub(crate) plan_id: String,
    pub(crate) stage: PlanStage,
    pub(crate) access_date: String,
    pub(crate) stations: Vec<StationSelection>,
    pub(crate) days: Vec<String>,
    #[serde(default)]
    pub(crate) availability: Option<AvailabilitySnapshot>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StationSelection {
    pub(crate) station: String,
    pub(crate) location: String,
    pub(crate) channels: Vec<String>,
    pub(crate) split_role: SplitRole,
    pub(crate) rationale: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AvailabilitySnapshot {
    pub(crate) source: AvailabilitySource,
    pub(crate) observed_at_utc: String,
    pub(crate) objects: Vec<ObjectAvailability>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AvailabilitySource {
    S3ListObjectsV2,
    S3HeadObject,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ObjectAvailability {
    pub(crate) key: String,
    pub(crate) size_bytes: u64,
    #[serde(default)]
    pub(crate) etag: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ObjectKind {
    ContinuousWaveform,
    StationXml,
    YearCatalog,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PlannedObject {
    pub(crate) kind: ObjectKind,
    pub(crate) bucket: String,
    pub(crate) region: String,
    pub(crate) key: String,
    pub(crate) network: String,
    pub(crate) station: Option<String>,
    pub(crate) location: Option<String>,
    pub(crate) channel: Option<String>,
    pub(crate) utc_day: Option<String>,
    pub(crate) size_bytes: Option<u64>,
    pub(crate) etag: Option<String>,
    pub(crate) content_sha256: Option<String>,
    pub(crate) source_terms_id: String,
    pub(crate) evidence_population: String,
    pub(crate) storage_namespace: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SourceTerms {
    pub(crate) terms_id: String,
    pub(crate) license_label: String,
    pub(crate) license_url: String,
    pub(crate) dataset_doi: String,
    pub(crate) network_doi: String,
    pub(crate) accessed_on: String,
    pub(crate) raw_payload_public_redistribution_authorized: bool,
    pub(crate) derived_window_public_redistribution_authorized: bool,
    pub(crate) trained_weight_public_redistribution_authorized: bool,
    pub(crate) japan_artifact_mixing_authorized: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Projection {
    pub(crate) station_count: usize,
    pub(crate) day_count_per_station: usize,
    pub(crate) station_days: u64,
    pub(crate) waveform_object_count: usize,
    pub(crate) stationxml_object_count: usize,
    pub(crate) catalog_object_count: usize,
    pub(crate) total_object_count: usize,
    pub(crate) resolved_object_count: usize,
    pub(crate) unresolved_object_count: usize,
    pub(crate) resolved_transfer_bytes: u64,
    pub(crate) transfer_ready: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Manifest {
    pub(crate) schema_version: String,
    pub(crate) plan_id: String,
    pub(crate) stage: PlanStage,
    pub(crate) request: PlanRequest,
    pub(crate) source_terms: SourceTerms,
    pub(crate) limits: StageLimits,
    pub(crate) projection: Projection,
    pub(crate) objects: Vec<PlannedObject>,
    pub(crate) acquisition_mode: String,
    pub(crate) network_access_performed: bool,
    pub(crate) raw_payloads_retained: bool,
    pub(crate) warning_capability: bool,
    pub(crate) qualification: String,
}

#[derive(Debug, Serialize)]
pub(crate) struct VerificationOutput {
    pub(crate) schema_version: &'static str,
    pub(crate) status: &'static str,
    pub(crate) plan_id: String,
    pub(crate) object_count: usize,
    pub(crate) unresolved_object_count: usize,
    pub(crate) transfer_ready: bool,
    pub(crate) network_access_performed: bool,
    pub(crate) warning_capability: bool,
    pub(crate) qualification: &'static str,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct OrdinalDay {
    pub(crate) year: i32,
    pub(crate) ordinal: u16,
}
