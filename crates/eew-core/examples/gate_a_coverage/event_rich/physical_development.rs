//! Bounded ordinary development export of the exact picker-consumed pipeline.
use super::{
    ConfiguredInterval, ConfiguredRun, EventRichConfiguration, IntervalExecutionContext,
    admit_station_snapshots, configured_station, development_request, execute_interval,
    find_repository_root, load_physical_development_configuration, sha256_hex,
    stage_two::{canonicalize_archive_sha256_fields, registered_fdsn},
    verify_event_rich_receipt_with_metadata, write_result_to_path,
};
use eew_core::{DetectorInputFrame, NormalizedWaveformRecord};
use eew_ingest::MiniSeedSamples;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    error::Error,
    path::{Path, PathBuf},
};

pub(super) const CONFIGURATION_IDENTITIES: (&str, &str, &str) = (
    "eew.physical-detector-input-development-run-configuration/1",
    "eew-core/physical-detector-input-development/1",
    "eew.physical-detector-input-development-production/1",
);
pub(super) const CONFIGURATION_IDENTITIES_V2: (&str, &str, &str) = (
    "eew.physical-detector-input-development-run-configuration/2",
    "eew-core/physical-detector-input-development/2",
    "eew.physical-detector-input-development-production/2",
);
pub(super) const CONFIGURATION_IDENTITIES_V3: (&str, &str, &str) = (
    "eew.physical-detector-input-development-run-configuration/3",
    "eew-core/physical-detector-input-development/3",
    "eew.physical-detector-input-development-production/3",
);
pub(super) const CONFIGURATION_IDENTITIES_V4: (&str, &str, &str) = (
    "eew.physical-detector-input-development-run-configuration/4",
    "eew-core/physical-detector-input-development/4",
    "eew.physical-detector-input-development-production/4",
);
pub(super) const CONFIGURATION_IDENTITIES_V5: (&str, &str, &str) = (
    "eew.physical-detector-input-development-run-configuration/5",
    "eew-core/physical-detector-input-development/5",
    "eew.physical-detector-input-development-production/5",
);
pub(super) const CONFIGURATION_IDENTITIES_V6: (&str, &str, &str) = (
    "eew.physical-detector-input-development-run-configuration/6",
    "eew-core/physical-detector-input-development/6",
    "eew.physical-detector-input-development-production/6",
);

pub(super) fn identities(
    configuration: &EventRichConfiguration,
) -> (&'static str, &'static str, &'static str) {
    if configuration.schema_version == CONFIGURATION_IDENTITIES_V6.0 {
        CONFIGURATION_IDENTITIES_V6
    } else if configuration.schema_version == CONFIGURATION_IDENTITIES_V5.0 {
        CONFIGURATION_IDENTITIES_V5
    } else if configuration.schema_version == CONFIGURATION_IDENTITIES_V4.0 {
        CONFIGURATION_IDENTITIES_V4
    } else if configuration.schema_version == CONFIGURATION_IDENTITIES_V3.0 {
        CONFIGURATION_IDENTITIES_V3
    } else if configuration.schema_version == CONFIGURATION_IDENTITIES_V2.0 {
        CONFIGURATION_IDENTITIES_V2
    } else {
        CONFIGURATION_IDENTITIES
    }
}
const MAX_BYTES: usize = 128 * 1_048_576;
const MAX_FRAMES: usize = 16_384;
const MAX_RECORDS: usize = 32_768;
const MAX_RECORD_SAMPLES: usize = 16_384;
const MAX_BASES: usize = MAX_FRAMES * 3;

pub(super) fn uses_complete_anchor(configuration: &EventRichConfiguration) -> bool {
    identities(configuration) != CONFIGURATION_IDENTITIES
}

pub(super) fn response_profile(
    configuration: &EventRichConfiguration,
) -> eew_core::ResponseCorrectionProfile {
    match identities(configuration) {
        CONFIGURATION_IDENTITIES => eew_core::ResponseCorrectionProfile::LegacyV3,
        CONFIGURATION_IDENTITIES_V5 => eew_core::ResponseCorrectionProfile::CompensatedAnchorV5,
        CONFIGURATION_IDENTITIES_V6 => eew_core::ResponseCorrectionProfile::NyquistRegularizedV6,
        _ => eew_core::ResponseCorrectionProfile::CompleteAnchorV4,
    }
}

pub(super) fn uses_admitted_continuity(configuration: &EventRichConfiguration) -> bool {
    matches!(
        identities(configuration),
        CONFIGURATION_IDENTITIES_V4 | CONFIGURATION_IDENTITIES_V5 | CONFIGURATION_IDENTITIES_V6
    )
}

fn uses_compact_bases(configuration: &EventRichConfiguration) -> bool {
    matches!(
        identities(configuration),
        CONFIGURATION_IDENTITIES_V3
            | CONFIGURATION_IDENTITIES_V4
            | CONFIGURATION_IDENTITIES_V5
            | CONFIGURATION_IDENTITIES_V6
    )
}

pub(super) fn export(arguments: impl Iterator<Item = String>) -> Result<(), Box<dyn Error>> {
    export_impl(arguments, ExportMode::Values)
}

pub(super) fn export_with_station_check(
    arguments: impl Iterator<Item = String>,
) -> Result<(), Box<dyn Error>> {
    export_impl(arguments, ExportMode::InputCheck)
}

#[derive(Clone, Copy, PartialEq)]
enum ExportMode {
    Values,
    InputCheck,
    Products,
    Diagnostics,
}

pub(super) fn export_station_products(
    arguments: impl Iterator<Item = String>,
) -> Result<(), Box<dyn Error>> {
    export_impl(arguments, ExportMode::Products)
}

pub(super) fn export_station_diagnostics(
    arguments: impl Iterator<Item = String>,
) -> Result<(), Box<dyn Error>> {
    export_impl(arguments, ExportMode::Diagnostics)
}

fn export_impl(
    arguments: impl Iterator<Item = String>,
    mode: ExportMode,
) -> Result<(), Box<dyn Error>> {
    let arguments = arguments.collect::<Vec<_>>();
    let (fields, metadata_receipt) = match arguments.as_slice() {
        [fields @ .., flag, path] if flag == "--metadata-receipt" => {
            (fields, Some(Path::new(path)))
        }
        fields => (fields, None),
    };
    if !(7..=8).contains(&fields.len()) {
        return Err(concat!(
            "usage: gate_a_coverage event-rich-physical-detector-input-development-export ",
            "<object-root> <receipt-json> <configuration-json> <configuration-sha256> ",
            "<development-request-json> <development-request-sha256> <new-absolute-result-json> ",
            "[declared-run-id] [--metadata-receipt <prior-receipt-json>]"
        )
        .into());
    }
    let output = PathBuf::from(&fields[6]);
    if !output.is_absolute() || output.exists() {
        return Err("physical development result must be new and absolute".into());
    }
    super::refuse_file_in_git_worktree(&output, "physical development output")?;
    let root = PathBuf::from(&fields[0]).canonicalize()?;
    if !root.is_dir() || find_repository_root(&root).is_some() {
        return Err("physical development inputs must be outside Git".into());
    }
    let (configuration, configuration_sha256) =
        load_physical_development_configuration(&PathBuf::from(&fields[2]), &fields[3])?;
    if matches!(mode, ExportMode::Products | ExportMode::Diagnostics)
        && !matches!(
            identities(&configuration),
            CONFIGURATION_IDENTITIES_V5 | CONFIGURATION_IDENTITIES_V6
        )
    {
        return Err(
            "physical station products require explicit development configuration /5 or /6".into(),
        );
    }
    let selected_run = if let Some(run_id) = fields.get(7) {
        configuration
            .required_runs
            .iter()
            .find(|candidate| candidate.run_id == *run_id)
            .ok_or_else(|| format!("physical development run id {run_id:?} is not declared"))?
            .clone()
    } else {
        ConfiguredRun {
            run_id: "development_ordinal_station_order".to_owned(),
            station_order: configuration
                .stations
                .iter()
                .map(|s| s.station_id.clone())
                .collect(),
        }
    };
    if configuration.intervals.len() > 2 {
        return Err("physical development export permits at most two intervals".into());
    }
    development_request::verify(&PathBuf::from(&fields[4]), &fields[5], &configuration)?;
    let receipt = verify_event_rich_receipt_with_metadata(
        &PathBuf::from(&fields[1]),
        &configuration,
        metadata_receipt,
    )?;
    let selected_stations = selected_run
        .station_order
        .iter()
        .map(|id| configured_station(&configuration, id))
        .collect::<Result<Vec<_>, _>>()?;
    let snapshots = admit_station_snapshots(&root, &receipt, &configuration, &selected_stations)?;
    let context = IntervalExecutionContext {
        root: &root,
        receipt: &receipt,
        configuration: &configuration,
        selected_run: &selected_run,
        snapshots: &snapshots,
    };
    let mut registrations = BTreeMap::new();
    let mut export = Values::default();
    let mut intervals = Vec::new();
    let mut station_checks = Vec::new();
    let mut station_products = Vec::new();
    for interval in &configuration.intervals {
        let execution = execute_interval(&context, interval, &mut registrations)?;
        if mode == ExportMode::InputCheck {
            station_checks.push(super::physical_station_input::check(
                &execution.frames,
                &interval.interval_id,
            )?);
        }
        if matches!(mode, ExportMode::Products | ExportMode::Diagnostics) {
            station_products.push(super::physical_station_products::census(
                &execution.frames,
                interval,
                mode == ExportMode::Diagnostics,
            )?);
        }
        let first_frame = export.frames.len();
        for frame in &execution.frames {
            export.push(frame, interval, &configuration)?;
        }
        let value = json!({"interval_id":interval.interval_id,"first_frame":first_frame,
            "frame_count":export.frames.len()-first_frame,"replay_and_readiness":execution.result});
        export.charge(&value)?;
        intervals.push(value);
    }
    let identity = identities(&configuration);
    let mut result = json!({"schema_version":identity.2,"exporter_identity":identity.1,
        "development_only":true,"registered_experiment_run":false,"stage_two_authorized":false,
        "evidence_class":configuration.evidence_class,"configuration_sha256":configuration_sha256,
        "development_request_sha256":fields[5],"receipt_sha256":configuration.corpus.acquisition_receipt_sha256,
        "native_sample_rate_hz":configuration.native_sample_rate_hz,"target_sample_rate_hz":configuration.target_sample_rate_hz,
        "station_order":selected_run.station_order,"intervals":intervals,"metadata":export.metadata,
        "records":export.records,"frames":export.frames,"maximum_bytes":MAX_BYTES,"maximum_frames":MAX_FRAMES,
        "maximum_records":MAX_RECORDS,"maximum_samples_per_record":MAX_RECORD_SAMPLES,
        "clock_boundary":"source-header sample times; synthetic archive processing clocks and record-end availability; no observed arrival or qualified UTC latency",
        "raw_provider_values_retained":true,"source_clock_accuracy_qualified":false,
        "network_access":false,"protected_access":false,"detector_threshold_tuning":false,
        "detector_or_picker_selection":false,"human_review":false,"warning_capability":false,
        "public_redistribution_authorized":false,"scientific_qualification":false,
        "qualification":"exact Rust production values and unavailable states for engineering reference checks; no physical/vector Gate A, detector/picker accuracy or operational qualification"});
    if let Some(metadata_hash) = &configuration.corpus.metadata_acquisition_receipt_sha256 {
        result["metadata_receipt_sha256"] = json!(metadata_hash);
    }
    if uses_complete_anchor(&configuration) {
        result["response_correction_profile"] =
            serde_json::to_value(response_profile(&configuration))?;
    }
    if uses_admitted_continuity(&configuration) {
        result["readiness_segment_profile"] = json!("admitted_precision_continuity_v2");
    }
    if uses_compact_bases(&configuration) {
        result["corrected_bases"] = serde_json::to_value(export.corrected_bases)?;
        result["resampled_bases"] = serde_json::to_value(export.resampled_bases)?;
        result["maximum_bases_per_stage"] = json!(MAX_BASES);
        result["frame_summary_layout"] = json!(
            "processing.component_coherence.orientation_window.resampling_window.correction_window.health_assessed_window.component_window; channel summaries keyed by canonical_source within their stage; shared bases referenced by stage SHA-256"
        );
    }
    canonicalize_archive_sha256_fields(&mut result)?;
    if mode == ExportMode::InputCheck {
        result = json!({
            "schema_version":"eew.physical-station-input-development-check/1",
            "physical_export":result,"station_input_checks":station_checks,
            "consumer_identity":eew_station::STATION_PROCESSOR_IDENTITY,
            "probe_semantics":"record exact detector input bits; emit no candidates or picks",
            "development_only":true,"pass":true,"human_review":false,
            "network_access":false,"protected_access":false,"warning_capability":false,
            "scientific_qualification":false
        });
    }
    if matches!(mode, ExportMode::Products | ExportMode::Diagnostics) {
        result = json!({
            "schema_version":if mode == ExportMode::Diagnostics { "eew.physical-station-products-development/2" } else { "eew.physical-station-products-development/1" },
            "physical_export":result,"station_product_census":station_products,
            "development_only":true,"registered_experiment_run":false,
            "network_access":false,"protected_access":false,"human_review":false,
            "detector_threshold_tuning":false,"detector_or_picker_selection":false,
            "scientific_qualification":false,"warning_capability":false,
            "public_redistribution_authorized":false
        });
    }
    let mut bytes = serde_json::to_vec(&result)?;
    bytes.push(b'\n');
    if bytes.len() > MAX_BYTES {
        return Err("physical development result exceeds byte bound".into());
    }
    write_result_to_path(&output, &bytes)
}

#[derive(Default)]
struct Values {
    records: BTreeMap<String, Value>,
    metadata: BTreeMap<String, Value>,
    frames: Vec<Value>,
    bytes: usize,
    corrected_bases: BTreeMap<String, Value>,
    resampled_bases: BTreeMap<String, Value>,
}
impl Values {
    fn corrected_basis(&mut self, basis: Value) -> Result<String, Box<dyn Error>> {
        let key = basis_key(b"eew-physical-development-corrected-basis-v1\0", &basis)?;
        if !self.corrected_bases.contains_key(&key) {
            if self.corrected_bases.len() >= MAX_BASES {
                return Err("physical corrected basis count bound exceeded".into());
            }
            self.charge(&basis)?;
            self.corrected_bases.insert(key.clone(), basis);
        }
        Ok(key)
    }

    fn resampled_basis(&mut self, mut basis: Value) -> Result<String, Box<dyn Error>> {
        let fields = basis
            .as_object_mut()
            .ok_or("resampled basis is not an object")?;
        let input = fields
            .remove("input_basis")
            .ok_or("resampled input basis absent")?;
        fields.insert(
            "input_basis_reference_sha256".to_owned(),
            json!(self.corrected_basis(input)?),
        );
        let key = basis_key(b"eew-physical-development-resampled-basis-v1\0", &basis)?;
        if !self.resampled_bases.contains_key(&key) {
            if self.resampled_bases.len() >= MAX_BASES {
                return Err("physical resampled basis count bound exceeded".into());
            }
            self.charge(&basis)?;
            self.resampled_bases.insert(key.clone(), basis);
        }
        Ok(key)
    }

    fn compact_frame(&mut self, frame: &mut Value) -> Result<(), Box<dyn Error>> {
        for (field, path) in [
            (
                "orientation",
                "/processing/component_coherence/orientation_window",
            ),
            (
                "resampling",
                "/processing/component_coherence/orientation_window/resampling_window",
            ),
            (
                "response_correction",
                "/processing/component_coherence/orientation_window/resampling_window/correction_window",
            ),
            (
                "component_window",
                "/processing/component_coherence/orientation_window/resampling_window/correction_window/health_assessed_window/component_window",
            ),
        ] {
            if frame.get(field) != frame.pointer(path) || frame.get(field).is_none() {
                return Err("physical duplicated summary disagrees with processing owner".into());
            }
            frame
                .as_object_mut()
                .ok_or("frame is not an object")?
                .remove(field);
        }
        for stage in ["corrected_channels", "resampled_channels"] {
            let owner_path = if stage == "corrected_channels" {
                "/processing/component_coherence/orientation_window/resampling_window/correction_window/channels"
            } else {
                "/processing/component_coherence/orientation_window/resampling_window/channels"
            };
            let owned = frame
                .pointer(owner_path)
                .and_then(Value::as_array)
                .ok_or("physical owned channel summaries absent")?
                .clone();
            for channel in frame[stage]
                .as_array_mut()
                .ok_or("physical channel array absent")?
            {
                let fields = channel.as_object_mut().ok_or("channel is not an object")?;
                let summary = fields
                    .remove("summary")
                    .ok_or("physical channel summary absent")?;
                let matching = owned
                    .iter()
                    .filter(|item| item["canonical_source"] == summary["canonical_source"])
                    .collect::<Vec<_>>();
                if summary["canonical_source"].as_str().is_none()
                    || matching.len() != 1
                    || matching[0] != &summary
                {
                    return Err("physical channel summary disagrees with processing owner".into());
                }
                fields.insert(
                    "canonical_source".to_owned(),
                    summary["canonical_source"].clone(),
                );
                if let Some(samples) = fields.get_mut("samples").and_then(Value::as_object_mut) {
                    let basis = samples
                        .remove("basis")
                        .ok_or("physical sample basis absent")?;
                    let key = if stage == "corrected_channels" {
                        self.corrected_basis(basis)?
                    } else {
                        self.resampled_basis(basis)?
                    };
                    samples.insert("basis_reference_sha256".to_owned(), json!(key));
                }
            }
        }
        if !frame["canonical"].is_null() {
            for input in frame["canonical"]["basis"]["inputs"]
                .as_array_mut()
                .ok_or("canonical inputs absent")?
            {
                let fields = input
                    .as_object_mut()
                    .ok_or("canonical input is not an object")?;
                let basis = fields
                    .remove("resampling_basis")
                    .ok_or("canonical resampling basis absent")?;
                fields.insert(
                    "resampling_basis_reference_sha256".to_owned(),
                    json!(self.resampled_basis(basis)?),
                );
            }
        }
        Ok(())
    }

    fn charge(&mut self, value: &Value) -> Result<(), Box<dyn Error>> {
        self.bytes = self
            .bytes
            .checked_add(serde_json::to_vec(value)?.len())
            .ok_or("physical development byte count overflow")?;
        if self.bytes > MAX_BYTES {
            return Err("physical development values exceed byte bound".into());
        }
        Ok(())
    }
    fn record(
        &mut self,
        record: &NormalizedWaveformRecord,
        interval: &ConfiguredInterval,
        configuration: &EventRichConfiguration,
    ) -> Result<String, Box<dyn Error>> {
        let normalization = record.summary();
        let fdsn = registered_fdsn(&normalization.canonical_source)?;
        let object = configuration
            .stations
            .iter()
            .flat_map(|s| &s.streams)
            .find(|s| s.fdsn == fdsn)
            .and_then(|s| {
                s.objects
                    .iter()
                    .find(|o| o.interval_id == interval.interval_id)
            })
            .ok_or("physical record has no declared archive object")?;
        let origin = json!({"object_key":object.key,"object_sha256":object.content_sha256,
            "record_ordinal":record.raw_transport().identity().sequence().get(),
            "receipt_sha256":configuration.corpus.acquisition_receipt_sha256,"metadata_epoch_sha256":normalization.metadata_epoch_sha256});
        let mut identity = b"eew-physical-development-record-reference-v1\0".to_vec();
        identity.extend(serde_json::to_vec(&origin)?);
        let key = sha256_hex(&identity);
        if self.records.contains_key(&key) {
            return Ok(key);
        }
        if self.records.len() >= MAX_RECORDS || record.original_samples().len() > MAX_RECORD_SAMPLES
        {
            return Err("physical development record/sample count bound exceeded".into());
        }
        if !self
            .metadata
            .contains_key(&normalization.metadata_epoch_sha256)
        {
            let mut value = serde_json::to_value(record.metadata())?;
            canonicalize_archive_sha256_fields(&mut value)?;
            self.charge(&value)?;
            self.metadata
                .insert(normalization.metadata_epoch_sha256.clone(), value);
        }
        let value = json!({"archive_origin":origin,"raw_transport":record.raw_transport(),
            "normalization":normalization,"admitted_samples":sample_bits(record.original_samples()),
            "scalar_physical":record.physical()});
        self.charge(&value)?;
        self.records.insert(key.clone(), value);
        Ok(key)
    }
    fn push(
        &mut self,
        frame: &DetectorInputFrame,
        interval: &ConfiguredInterval,
        configuration: &EventRichConfiguration,
    ) -> Result<(), Box<dyn Error>> {
        if self.frames.len() >= MAX_FRAMES {
            return Err("physical development frame count bound exceeded".into());
        }
        for channel in frame.response_correction().channels() {
            if channel
                .corrected()
                .is_some_and(|samples| samples.values().iter().any(|v| !v.is_finite()))
            {
                return Err("nonfinite corrected development value".into());
            }
        }
        for channel in frame.resampling().channels() {
            if channel
                .resampled()
                .is_some_and(|samples| samples.values().iter().any(|v| !v.is_finite()))
            {
                return Err("nonfinite resampled development value".into());
            }
        }
        if frame.canonical().is_some_and(|samples| {
            samples
                .values()
                .iter()
                .any(|v| !v.z_up.is_finite() || !v.north.is_finite() || !v.east.is_finite())
        }) {
            return Err("nonfinite canonical development value".into());
        }
        let mut slices = Vec::new();
        for slice in frame.component_window().slices() {
            let reference = self.record(slice.record(), interval, configuration)?;
            slices.push(json!({"record_reference_sha256":reference,"raw_record_sha256":slice.record().capture().record_id,
                "source_first_index":slice.source_first_index(),"window_first_index":slice.window_first_index(),
                "sample_count":slice.count(),"observed_grid":slice.observed_grid()}));
        }
        let corrected=frame.response_correction().channels().iter().map(|channel|json!({"summary":channel.summary(),
            "samples":channel.corrected().map(|samples|json!({"unit":samples.unit(),"values":samples.values(),"basis":samples.basis()}))})).collect::<Vec<_>>();
        let resampled=frame.resampling().channels().iter().map(|channel|json!({"summary":channel.summary(),
            "samples":channel.resampled().map(|samples|json!({"unit":samples.unit(),"values":samples.values(),"basis":samples.basis(),
                "output_start_utc":samples.output_start_utc(),"output_end_exclusive_utc":samples.output_end_exclusive_utc()}))})).collect::<Vec<_>>();
        let canonical=frame.canonical().map(|samples|json!({"unit":samples.unit(),"basis":samples.basis(),"validity":samples.validity(),
            "output_start_utc":samples.output_start_utc(),"output_end_exclusive_utc":samples.output_end_exclusive_utc(),
            "axes":["z_up","north","east"],"values":samples.values().iter().map(|v|[v.z_up,v.north,v.east]).collect::<Vec<_>>()}));
        let mut value = json!({"interval_id":interval.interval_id,"processing":frame.summary(),
            "component_window":frame.component_window().summary(),"slices":slices,
            "response_correction":frame.response_correction().summary(),"corrected_channels":corrected,
            "resampling":frame.resampling().summary(),"resampled_channels":resampled,
            "orientation":frame.orientation().summary(),"canonical":canonical});
        canonicalize_archive_sha256_fields(&mut value)?;
        if uses_compact_bases(configuration) {
            self.compact_frame(&mut value)?;
        }
        self.charge(&value)?;
        self.frames.push(value);
        Ok(())
    }
}

fn basis_key(domain: &[u8], basis: &Value) -> Result<String, Box<dyn Error>> {
    let mut bytes = domain.to_vec();
    bytes.extend(serde_json::to_vec(basis)?);
    Ok(sha256_hex(&bytes))
}

fn sample_bits(samples: &MiniSeedSamples) -> Value {
    match samples {
        MiniSeedSamples::Integer(values) => json!({"sample_type":"integer","values":values}),
        MiniSeedSamples::Float32(values) => {
            json!({"sample_type":"float32","value_bits":values.iter().map(|v|v.to_bits()).collect::<Vec<_>>()})
        }
        MiniSeedSamples::Float64(values) => {
            json!({"sample_type":"float64","value_bits":values.iter().map(|v|v.to_bits()).collect::<Vec<_>>()})
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compact_encoding_retains_exact_bases_and_refuses_divergent_summaries()
    -> Result<(), Box<dyn Error>> {
        let corrected_basis = json!({"method_identity":"correction/4","gain":-0.0});
        let resampled_basis =
            json!({"method_identity":"resampling/2","input_basis":corrected_basis});
        let channel = json!({"canonical_source":"FDSN:XX_TEST__H_H_Z","availability":"available"});
        let component = json!({"phase_nanos":8394000,"originals_retained":true});
        let correction =
            json!({"channels":[channel],"health_assessed_window":{"component_window":component}});
        let resampling = json!({"channels":[channel],"correction_window":correction});
        let orientation = json!({"resampling_window":resampling});
        let original = json!({"processing":{"component_coherence":{"orientation_window":orientation}},
            "component_window":component,"response_correction":correction,"resampling":resampling,"orientation":orientation,
            "corrected_channels":[{"summary":channel,"samples":{"unit":"metres_per_second","values":[-0.0,1.0],"basis":corrected_basis}}],
            "resampled_channels":[{"summary":channel,"samples":{"unit":"metres_per_second","values":[-0.0],"basis":resampled_basis}}],
            "canonical":{"basis":{"inputs":[{"resampling_basis":resampled_basis}]},"values":[[-0.0,1.0,2.0]]}});
        let mut values = Values::default();
        let mut compact = original.clone();
        values.compact_frame(&mut compact)?;
        assert_eq!(compact["processing"], original["processing"]);
        assert!(compact.get("response_correction").is_none());
        assert_eq!(
            compact["corrected_channels"][0]["samples"]["values"],
            original["corrected_channels"][0]["samples"]["values"]
        );
        let key = compact["corrected_channels"][0]["samples"]["basis_reference_sha256"]
            .as_str()
            .ok_or("missing corrected reference")?;
        assert_eq!(values.corrected_bases[key], corrected_basis);
        let reference = compact["resampled_channels"][0]["samples"]["basis_reference_sha256"]
            .as_str()
            .ok_or("missing resampled reference")?;
        let mut reconstructed = values.resampled_bases[reference].clone();
        let key = reconstructed
            .as_object_mut()
            .ok_or("basis object")?
            .remove("input_basis_reference_sha256")
            .ok_or("input reference")?;
        reconstructed["input_basis"] =
            values.corrected_bases[key.as_str().ok_or("reference string")?].clone();
        assert_eq!(reconstructed, resampled_basis);
        assert_eq!(
            compact["canonical"]["basis"]["inputs"][0]["resampling_basis_reference_sha256"],
            reference
        );
        assert_eq!(values.corrected_bases.len(), 1);
        assert_eq!(values.resampled_bases.len(), 1);
        let mut mismatch = original.clone();
        mismatch["orientation"]["unexpected"] = json!(true);
        assert!(Values::default().compact_frame(&mut mismatch).is_err());
        let mut mismatch = original;
        mismatch["corrected_channels"][0]["summary"]["unexpected"] = json!(true);
        assert!(Values::default().compact_frame(&mut mismatch).is_err());
        let mut exhausted = Values {
            bytes: MAX_BYTES,
            ..Values::default()
        };
        assert!(exhausted.corrected_basis(corrected_basis).is_err());
        assert!(exhausted.corrected_bases.is_empty());
        Ok(())
    }
    #[test]
    fn archive_capture_absence_is_preserved_without_weakening_other_hashes() {
        let mut marker = json!({"normalization":{"capture_manifest_sha256":""}});
        assert!(super::super::stage_two::canonicalize_sha256_fields(&mut marker.clone()).is_err());
        canonicalize_archive_sha256_fields(&mut marker).expect("archive marker");
        assert_eq!(marker["normalization"]["capture_manifest_sha256"], "");
        assert!(canonicalize_archive_sha256_fields(&mut json!({"receipt_sha256":""})).is_err());
    }
    #[test]
    fn original_float_bits_preserve_nonfinite_values_and_signed_zero() {
        let values = MiniSeedSamples::Float64(vec![-0.0, f64::from_bits(0x7ff8000000000001)]);
        assert_eq!(
            sample_bits(&values)["value_bits"],
            json!([1_u64 << 63, 0x7ff8000000000001_u64])
        );
        assert_eq!(
            sample_bits(&MiniSeedSamples::Integer(vec![-1, 0, 1]))["values"],
            json!([-1, 0, 1])
        );
    }
    #[test]
    fn cumulative_bytes_are_refused_before_values_are_retained() -> Result<(), Box<dyn Error>> {
        let mut values = Values {
            bytes: MAX_BYTES,
            ..Values::default()
        };
        assert!(values.charge(&json!(1)).is_err());
        assert!(values.frames.is_empty() && values.records.is_empty());
        let mut overflow = Values {
            bytes: usize::MAX,
            ..Values::default()
        };
        assert!(overflow.charge(&json!(1)).is_err());
        Ok(())
    }
}
