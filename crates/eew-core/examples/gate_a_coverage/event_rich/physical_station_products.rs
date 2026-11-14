//! Actual, fixed unselected classical station products for bounded development.
use std::{collections::BTreeMap, error::Error};

use eew_core::{DetectorInputFrame, ManualClock};
use eew_detect::{
    CandidateDetector,
    baer_kradolfer::{Config as BaerConfig, Detector as BaerDetector},
    recursive_sta_lta::{Config as StaConfig, Detector as StaDetector},
};
use eew_domain::ServerReceiptTimestamp;
use eew_station::{StationError, StationProcessor, StationProcessorConfig};
use serde_json::{Value, json};

use super::ConfiguredInterval;

const MAX_FRAMES: usize = 16_384;
const MAX_PRODUCTS_PER_METHOD: usize = 16_384;
const MAX_BYTES_PER_METHOD: usize = 128 * 1_048_576;

pub(super) fn census(
    frames: &[DetectorInputFrame],
    interval: &ConfiguredInterval,
    diagnostics_enabled: bool,
) -> Result<Value, Box<dyn Error>> {
    let sta = observe(frames, interval, diagnostics_enabled, |rate_hz| {
        StaDetector::new(StaConfig::unselected(), rate_hz).map_err(|error| {
            StationError::UnusableDetector {
                rate_hz,
                detail: error.to_string(),
            }
        })
    })?;
    let baer = observe(frames, interval, diagnostics_enabled, |rate_hz| {
        BaerDetector::new(BaerConfig::unselected(), rate_hz).map_err(|error| {
            StationError::UnusableDetector {
                rate_hz,
                detail: error.to_string(),
            }
        })
    })?;
    let mut result = json!({
        "interval":interval,"methods":[sta,baer],
        "consumer_identity":eew_station::STATION_PROCESSOR_IDENTITY,
        "station_processor_configuration":StationProcessorConfig::unselected(),
        "state_initialization":"fresh processor per method and configured interval; all producer frames including padding supplied in order",
        "frame_reference_semantics":"interval_frame_ordinal indexes the parent physical export interval, including unavailable frames",
        "source_time_semantics":"original canonical causal computation grid; response and resampling delays retained in parent frame basis; no lag adjustment",
        "clock_boundary":"synthetic upstream preprocessing completion used as zero-handoff/zero-compute adapter clock; no observed arrival or qualified latency",
        "declined_pick_reasons_available":diagnostics_enabled,
        "method_noise_learning_and_warmup_ranges_available":diagnostics_enabled,
        "decline_semantics":if diagnostics_enabled { "actual typed terminal P/S rejections; incomplete refinement waits and pending work discarded by resets are separate dispositions" } else { "actual cumulative/per-frame declined-pick counts; individual rejection reasons are not exposed by StationProcessor and are not inferred" },
        "maximum_frames_per_method":MAX_FRAMES,
        "maximum_products_per_method":MAX_PRODUCTS_PER_METHOD,
        "maximum_bytes_per_method":MAX_BYTES_PER_METHOD,
        "review_status":"unreviewed","threshold_tuning":false,
        "detector_or_picker_selection":false,"human_review":false,
        "scientific_qualification":false,"warning_capability":false
    });
    if diagnostics_enabled {
        result["diagnostic_schema"] = json!(eew_station::STATION_FRAME_DIAGNOSTICS_SCHEMA);
        result["pick_assessment_inputs_available"] = json!(true);
        result["refusal_numeric_semantics"] = json!(
            "numeric_f64_bits are authoritative little-endian IEEE-754 for every rejection measurement; the ordinary numeric JSON projection is null for nonfinite values"
        );
        result["observation_range_semantics"] = json!(
            "half-open original canonical array indices; actual before/after phase and characteristic availability, returned noise update and detector sample-count advancement; no inferred calibrated readiness or phase truth"
        );
        result["pick_assessment_semantics"] = json!(
            "actual emitted-pick assessment arguments at frame completion; covariance includes the valid suffix and energy is split at the candidate crossing over its retained ring, not at the refined onset; indices are since the last reset, with exact measurement f64 bits; no phase truth or selection claim"
        );
        result["maximum_candidate_and_disposition_records_per_method"] =
            json!(MAX_PRODUCTS_PER_METHOD);
    }
    Ok(result)
}

fn observe<D, F>(
    frames: &[DetectorInputFrame],
    interval: &ConfiguredInterval,
    diagnostics_enabled: bool,
    make_detector: F,
) -> Result<Value, Box<dyn Error>>
where
    D: CandidateDetector + Clone,
    F: Fn(f64) -> Result<D, StationError>,
{
    if frames.len() > MAX_FRAMES {
        return Err("physical station census frame bound exceeded".into());
    }
    let config = StationProcessorConfig::unselected();
    let mut configurations = BTreeMap::new();
    for frame in frames {
        if let Some(rate) = frame.target_sample_rate_hz()
            && !configurations.contains_key(&rate)
        {
            let detector = make_detector(f64::from(rate))?;
            configurations.insert(rate, json!({
                "detector":detector.detector(),"detector_version":detector.detector_version(),
                "configuration":detector.configuration()?,
                "station_configuration_sha256":config.configuration_identity(&detector)?,
                "threshold_basis":detector.threshold_basis(),"threshold_version":detector.threshold_version()
            }));
        }
    }
    let mut processor = StationProcessor::new(config, make_detector)?;
    let mut rows = Vec::new();
    let mut products = 0_usize;
    let mut bytes = 0_usize;
    for (ordinal, frame) in frames.iter().enumerate() {
        let before = processor.statistics();
        let timing = frame.timing_breakdown()?;
        let clock = ManualClock::new(
            ServerReceiptTimestamp::new(timing.processing_completed_at_utc),
            timing.processing_completed_at_monotonic,
        );
        // A scientific error fails the entire export. Never skip an errored
        // frame, alter bounds/settings, or present a partial census as complete.
        let outcome = if diagnostics_enabled {
            processor.observe_with_diagnostics(frame, &clock)?
        } else {
            processor.observe(frame, &clock)?
        };
        let after = processor.statistics();
        let candidates = outcome.candidates().iter().map(|candidate| {
            candidate.validate()?;
            Ok(json!({"product":candidate,
                "first_crossing_grid_within_requested_interval":within(candidate.first_crossing_utc.unix_nanos(),interval),
                "latest_sample_grid_within_requested_interval":within(candidate.latest_sample_utc.unix_nanos(),interval),
                "review_status":"unreviewed"}))
        }).collect::<Result<Vec<_>,Box<dyn Error>>>()?;
        let picks = outcome.picks().iter().map(|pick| {
            pick.validate()?;
            Ok(json!({"product":pick,"onset_grid_within_requested_interval":within(pick.onset_utc.unix_nanos(),interval),
                "review_status":"unreviewed"}))
        }).collect::<Result<Vec<_>,Box<dyn Error>>>()?;
        products = products
            .checked_add(candidates.len())
            .and_then(|n| n.checked_add(picks.len()))
            .ok_or("physical station product count overflow")?;
        if let Some(diagnostics) = outcome.diagnostics() {
            products = products
                .checked_add(diagnostics.declined_picks.len())
                .and_then(|n| n.checked_add(diagnostics.deferred_picks.len()))
                .and_then(|n| n.checked_add(diagnostics.discarded_pending_candidates.len()))
                .and_then(|n| n.checked_add(diagnostics.pick_assessments.len()))
                .ok_or("physical station disposition count overflow")?;
        }
        if products > MAX_PRODUCTS_PER_METHOD {
            return Err("physical station census product bound exceeded".into());
        }
        let mut row = json!({"interval_frame_ordinal":ordinal,
            "group":frame.component_window().summary().group,
            "window_index":frame.component_window().summary().window_timing_basis.window_index,
            "canonical_validity":frame.canonical().map(|s|s.validity()),
            "unit":frame.unit(),"target_sample_rate_hz":frame.target_sample_rate_hz(),
            "component_eligibility":frame.component_window().summary().eligibility,
            "valid_values_offered":after.samples_observed.checked_sub(before.samples_observed).ok_or("station sample counter reversed")?,
            "declined_picks":after.declined_picks.checked_sub(before.declined_picks).ok_or("station decline counter reversed")?,
            "resets":outcome.resets(),"precision_continuity":outcome.precision_continuity(),
            "statistics_after":after,"candidates":candidates,"picks":picks});
        if let Some(diagnostics) = outcome.diagnostics() {
            row["station_frame_diagnostics"] = serde_json::to_value(diagnostics)?;
        }
        bytes = bytes
            .checked_add(serde_json::to_vec(&row)?.len())
            .ok_or("physical station census byte count overflow")?;
        if bytes > MAX_BYTES_PER_METHOD {
            return Err("physical station census byte bound exceeded".into());
        }
        rows.push(row);
    }
    Ok(
        json!({"factory_configurations_by_canonical_rate":configurations,
        "statistics":processor.statistics(),"frames":rows}),
    )
}

fn within(time: i64, interval: &ConfiguredInterval) -> bool {
    interval.start_unix_nanos <= time && time < interval.end_exclusive_unix_nanos
}
