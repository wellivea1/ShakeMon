//! Compare available native inputs on the two original qualified vertical streams.
//! The two 36-second development cuts are exposed; neither provides phase truth.
use eew_backend::live_station::{DevelopmentStationProcessor, development_input_config};
use eew_core::{
    AssembledComponentWindow, ComponentAssembler, ComponentReleasePolicy, ManualClock,
    NormalizedWaveformRecord, QualifiedCountDetectorInputAnalyzer,
    QualifiedCountDetectorInputConfig, QualifiedCountInitialization, WaveformHealthAnalyzer,
};
use eew_detect::recursive_sta_lta::{Config, Detector};
use eew_domain::{MonotonicTimestamp, ServerReceiptTimestamp, UtcTimestamp};
use eew_protocol::{BuildIdentity, OpaqueId, ProducerIdentity, Sha256Hex};
use eew_station::{
    QualifiedCountStationError, QualifiedCountStationProcessor,
    QualifiedCountStationProcessorConfig,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, error::Error, path::Path, sync::Arc};

fn make_detector(rate: f64) -> Result<Detector, QualifiedCountStationError> {
    Detector::new(Config::unselected(), rate).map_err(|e| {
        QualifiedCountStationError::UnusableDetector {
            rate_hz: rate,
            detail: e.to_string(),
        }
    })
}

fn compare(
    records: &[&Arc<NormalizedWaveformRecord>],
    vertical: &str,
    start: i64,
    divisor: i64,
    producer: &ProducerIdentity,
) -> Result<Value, Box<dyn Error>> {
    let config = development_input_config()?;
    let mut physical = DevelopmentStationProcessor::new_with_working_retirement(producer.clone())?;
    physical.enable_frame_observations();
    let count_config = QualifiedCountDetectorInputConfig::new(8, 1024)?
        .with_initialization(QualifiedCountInitialization::FirstSampleAnchor)
        .with_development_profile97();
    let station_config = QualifiedCountStationProcessorConfig::new(8)?
        .with_initialization(QualifiedCountInitialization::FirstSampleAnchor)
        .with_development_profile97();
    let mut assembler = ComponentAssembler::with_release_policy(
        config.component_assembly(),
        ComponentReleasePolicy::Deadline,
    );
    let mut health = WaveformHealthAnalyzer::new(config.waveform_health());
    let mut counts = QualifiedCountDetectorInputAnalyzer::new(count_config);
    let mut station = QualifiedCountStationProcessor::new(station_config, make_detector);
    let mut reasons = BTreeMap::<String, u64>::new();
    let mut valid_frames = 0;
    let mut numerical = Sha256::new();
    let mut trace = Sha256::new();
    let mut candidates = Vec::new();
    let mut observe = |windows: Vec<AssembledComponentWindow>,
                       clock: &ManualClock|
     -> Result<(), Box<dyn Error>> {
        for window in windows {
            let assessed = health.assess_window(&window)?;
            for frame in counts.process_window(&window, &assessed, clock)? {
                let summary = frame.summary();
                assert!(
                    !summary.sensitivity_applied
                        && !summary.response_removed
                        && !summary.orientation_applied
                        && !summary.resampled
                        && !summary.warning_capability
                );

                trace.update(serde_json::to_vec(&(
                    summary.output_start_utc.unix_nanos(),
                    summary.input_sample_count,
                    summary.output_sample_count,
                    &summary.input_count_bits_sha256,
                    &summary.output_value_bits_sha256,
                    summary
                        .validity
                        .as_ref()
                        .and_then(|v| v.valid_from_sample_index),
                ))?);
                trace.update(b"\n");
                let reason = serde_json::to_string(&summary.availability)?;
                *reasons.entry(reason).or_default() += 1;
                if let Some(values) = frame.valid_values().filter(|v| !v.is_empty()) {
                    valid_frames += 1;
                    for value in values {
                        numerical.update(value.to_bits().to_le_bytes());
                    }
                }
                for candidate in station.observe(&frame, clock)?.candidates() {
                    candidates.push(serde_json::to_value(candidate)?);
                }
            }
        }
        Ok(())
    };
    let mut original = Sha256::new();
    let mut vertical_records = 0;
    let mut vertical_samples = 0;
    let mut physical_valid = 0;
    let mut late = 0;
    let clock = |elapsed: i64| -> Result<(ManualClock, MonotonicTimestamp), Box<dyn Error>> {
        let mono = MonotonicTimestamp::from_nanos(u64::try_from(elapsed)?);
        let utc = ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(
            start + 60_000_000_000 + elapsed,
        )?);
        Ok((ManualClock::new(utc, mono), mono))
    };
    for record in records {
        let input = record.admitted_miniseed();
        let (now, mono) = clock((input.start_time_utc().unix_nanos() - start) / divisor)?;
        physical.ingest(record, &now)?;
        physical_valid += physical
            .take_frame_observations()
            .iter()
            .map(|f| f.valid_samples_offered)
            .sum::<u64>();
        let windows = if input.source().source().canonical() == vertical {
            vertical_records += 1;
            vertical_samples += input.samples().len();
            original.update(input.raw_sha256().as_bytes());
            let admitted = assembler.ingest(record, mono)?;
            late += usize::from(matches!(
                admitted.observation().disposition,
                eew_core::ComponentInputDisposition::Late { .. }
            ));
            admitted.into_emitted()
        } else {
            assembler.advance_to(mono)?
        };
        observe(windows, &now)?;
    }
    let (finished, _) = clock(37_000_000_000)?;
    physical.finish(&finished)?;
    physical_valid += physical
        .take_frame_observations()
        .iter()
        .map(|f| f.valid_samples_offered)
        .sum::<u64>();
    observe(assembler.finish()?, &finished)?;
    let count_station = station.statistics();
    assert_eq!(usize::try_from(count_station.candidates)?, candidates.len());
    Ok(
        json!({"station_inputs":records.len(),"vertical_source":vertical,"vertical_records":vertical_records,"vertical_raw_samples":vertical_samples,
        "original_vertical_packet_identity_sha256":format!("{:x}",original.finalize()),"physical_frames":physical.summary().frames_consumed,
        "physical_valid_samples_offered":physical_valid,"physical_valid_grid_duration_nanos":physical_valid.checked_mul(20_000_000).ok_or("50 Hz grid duration")?,"physical_configuration_sha256":physical.summary().configuration_sha256,"physical_candidates":physical.summary().candidates,"physical_picks":physical.summary().picks,
        "count_valid_grid_duration_nanos":count_station.valid_samples_observed.checked_mul(10_000_000).ok_or("100 Hz grid duration")?,"count_inputs_late":late,"count_input":counts.statistics(),"count_station":count_station,"count_configuration_sha256":format!("{:x}",Sha256::digest(serde_json::to_vec(&(count_config,station_config,Config::unselected()))?)),"count_frames_with_valid_samples":valid_frames,
        "ordered_count_frame_values_and_validity_sha256":format!("{:x}",trace.finalize()),"count_valid_sample_bits_sha256":format!("{:x}",numerical.finalize()),"count_availability":reasons,"count_candidates":candidates}),
    )
}

#[test]
#[ignore = "pinned six-station development archive; set EEW_REGIONAL_NATURAL_SESSION, EEW_VERTICAL_SESSION_SHA256 and EEW_VERTICAL_COUNT_RESULT"]
fn compare_qualified_vertical_counts_to_native_physical_admission() -> Result<(), Box<dyn Error>> {
    let descriptor = std::env::var("EEW_REGIONAL_NATURAL_SESSION")?;
    let output = std::env::var("EEW_VERTICAL_COUNT_RESULT")?;
    let input = Path::new(&descriptor);
    let descriptor_sha = format!("{:x}", Sha256::digest(std::fs::read(input)?));
    assert_eq!(
        descriptor_sha,
        std::env::var("EEW_VERTICAL_SESSION_SHA256")?,
        "original descriptor pin"
    );
    let mut session = eew_backend::historical::verify_file_path(input)?;
    assert_ne!(
        session.descriptor().evidence_class,
        "synthetic_fault_injection"
    );
    let origin = session.descriptor().start_unix_nanos;
    let archive = eew_backend::read_session(&mut session)?;
    let producer = ProducerIdentity {
        component: "retained.count-input".to_owned(),
        build: BuildIdentity {
            build_id: OpaqueId::new("build_id", "authored.count-comparison")?,
            version: "test".to_owned(),
            target: "local".to_owned(),
            dirty: true,
            commit_sha: "0".repeat(40),
        },
        configuration_sha256: Sha256Hex::parse(&"0".repeat(64))?,
    };
    let mut result = BTreeMap::new();
    for (role, offset) in [
        ("pre_origin_comparison", 170_i64),
        ("event_centered", 514_i64),
    ] {
        let start = origin + offset * 1_000_000_000;
        let mut stations = BTreeMap::new();
        for (station, vertical, expected) in [
            (
                "PASC",
                "FDSN:CI_PASC_00_H_H_Z",
                if offset == 170 { 12 } else { 14 },
            ),
            ("GSC", "FDSN:CI_GSC__H_N_Z", 6),
        ] {
            let prefix = vertical.strip_suffix('Z').ok_or("vertical source")?;
            let mut selected: Vec<_> = archive
                .normalized()
                .iter()
                .filter(|r| {
                    let m = r.admitted_miniseed();
                    let code = m.source().source().canonical();
                    code.starts_with(prefix)
                        && m.start_time_utc().unix_nanos() >= start
                        && m.start_time_utc().unix_nanos() < start + 36_000_000_000
                })
                .collect();
            selected.sort_by_cached_key(|r| {
                (
                    r.admitted_miniseed().start_time_utc(),
                    r.summary().canonical_source,
                )
            });
            let mut comparisons = BTreeMap::new();
            for (name, divisor) in [("sample_start_spacing", 1), ("compressed_20x", 20)] {
                let comparison = compare(&selected, vertical, start, divisor, &producer)?;
                assert_eq!(comparison["vertical_records"], expected);
                comparisons.insert(name, comparison);
            }
            stations.insert(station, comparisons);
        }
        result.insert(role, stations);
    }
    let result = json!({"source_descriptor_sha256":descriptor_sha,"cuts":result,"configuration":"existing unselected recursive STA/LTA, qualified vertical /3 first-sample prehistory and existing physical native profile",
        "clock_boundary":"processing UTC begins sixty seconds after each cut start; monotonic progression uses corrected record start spacing or its 20x compression; both lanes receive the same station delivery clock ticks, then finish at 37 s; original sample, capture and metadata lineage retained",
        "evidence_class":"historical_scientific_replay","warning_capability":false,"provider_contacted":false,
        "qualification":"two exposed SCEDC development cuts; candidates are unselected. Pre-origin data have no adjudicated quiet labels. No protected result, detector comparison claim, phase accuracy, physical amplitude from counts or qualified latency."});
    let file = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(output)?;
    serde_json::to_writer_pretty(file, &result)?;
    Ok(())
}
