//! Bounded ordinary development export of the exact picker-consumed pipeline.
use super::{
    ConfiguredInterval, ConfiguredRun, EventRichConfiguration, IntervalExecutionContext,
    admit_station_snapshots, configured_station, development_request, execute_interval,
    find_repository_root, load_physical_development_configuration, sha256_hex,
    stage_two::{canonicalize_archive_sha256_fields, registered_fdsn},
    verify_event_rich_receipt, write_result_to_path,
};
use eew_core::{DetectorInputFrame, NormalizedWaveformRecord};
use eew_ingest::MiniSeedSamples;
use serde_json::{Value, json};
use std::{collections::BTreeMap, error::Error, path::PathBuf};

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

pub(super) fn identities(
    configuration: &EventRichConfiguration,
) -> (&'static str, &'static str, &'static str) {
    if configuration.schema_version == CONFIGURATION_IDENTITIES_V2.0 {
        CONFIGURATION_IDENTITIES_V2
    } else {
        CONFIGURATION_IDENTITIES
    }
}
const MAX_BYTES: usize = 128 * 1_048_576;
const MAX_FRAMES: usize = 16_384;
const MAX_RECORDS: usize = 32_768;
const MAX_RECORD_SAMPLES: usize = 16_384;

pub(super) fn export(arguments: impl Iterator<Item = String>) -> Result<(), Box<dyn Error>> {
    let fields = arguments.collect::<Vec<_>>();
    if fields.len() != 7 {
        return Err(concat!(
            "usage: gate_a_coverage event-rich-physical-detector-input-development-export ",
            "<object-root> <receipt-json> <configuration-json> <configuration-sha256> ",
            "<development-request-json> <development-request-sha256> <new-absolute-result-json>"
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
    if configuration.intervals.len() > 2 {
        return Err("physical development export permits at most two intervals".into());
    }
    development_request::verify(&PathBuf::from(&fields[4]), &fields[5], &configuration)?;
    let receipt = verify_event_rich_receipt(&PathBuf::from(&fields[1]), &configuration)?;
    let selected_run = ConfiguredRun {
        run_id: "development_ordinal_station_order".to_owned(),
        station_order: configuration
            .stations
            .iter()
            .map(|s| s.station_id.clone())
            .collect(),
    };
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
    for interval in &configuration.intervals {
        let execution = execute_interval(&context, interval, &mut registrations)?;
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
    if identity == CONFIGURATION_IDENTITIES_V2 {
        result["response_correction_profile"] =
            serde_json::to_value(eew_core::ResponseCorrectionProfile::CompleteAnchorV4)?;
    }
    canonicalize_archive_sha256_fields(&mut result)?;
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
}
impl Values {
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
        self.charge(&value)?;
        self.frames.push(value);
        Ok(())
    }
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
