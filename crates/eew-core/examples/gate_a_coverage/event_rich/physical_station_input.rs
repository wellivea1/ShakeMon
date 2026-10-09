//! Bounded value-consumption diagnostic through the actual station processor.
//! The probe emits no candidates/picks and makes no seismic classifications.
use std::{cell::RefCell, collections::BTreeMap, error::Error, rc::Rc};

use eew_core::{DetectorInputFrame, ManualClock};
use eew_detect::{CandidateDetector, Phase, ResetReason, Step, ThresholdBasis};
use eew_domain::ServerReceiptTimestamp;
use eew_station::{StationProcessor, StationProcessorConfig};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

#[derive(Debug, Default)]
struct Trace {
    count: u64,
    hash: Sha256,
}

#[derive(Clone, Debug)]
struct Probe {
    rate_hz: f64,
    trace: Rc<RefCell<Trace>>,
    seen: u64,
    reset: ResetReason,
}

impl CandidateDetector for Probe {
    fn configuration(&self) -> Result<eew_detect::DetectorConfiguration, serde_json::Error> {
        Ok(eew_detect::DetectorConfiguration {
            sample_rate_hz: self.rate_hz,
            parameters: json!({"emits_candidates": false}),
        })
    }

    fn detector(&self) -> &'static str {
        "engineering-canonical-consumption-probe"
    }
    fn detector_version(&self) -> &'static str {
        "1"
    }
    fn threshold_basis(&self) -> ThresholdBasis {
        ThresholdBasis::Unselected
    }
    fn threshold_version(&self) -> &str {
        "none"
    }
    fn observe(&mut self, value: f64, _eligibility: eew_detect::Eligibility) -> Step {
        let mut trace = self.trace.borrow_mut();
        trace.count += 1;
        trace.hash.update(value.to_bits().to_le_bytes());
        self.seen += 1;
        Step {
            characteristic_value: 0.0,
            phase: Phase::Quiet,
            noise_updated: false,
            candidate: None,
        }
    }
    fn reset(&mut self, reason: ResetReason) {
        self.seen = 0;
        self.reset = reason;
    }
    fn phase(&self) -> Phase {
        Phase::Quiet
    }
    fn samples_seen(&self) -> u64 {
        self.seen
    }
    fn characteristic_value(&self) -> Option<f64> {
        None
    }
    fn last_reset(&self) -> ResetReason {
        self.reset
    }
    fn eligibility_reasons(&self) -> Vec<eew_detect::EligibilityReason> {
        Vec::new()
    }
}

pub(super) fn check(
    frames: &[DetectorInputFrame],
    interval_id: &str,
) -> Result<Value, Box<dyn Error>> {
    let trace = Rc::new(RefCell::new(Trace::default()));
    let mut processor = StationProcessor::new(StationProcessorConfig::unselected(), |rate_hz| {
        Ok(Probe {
            rate_hz,
            trace: trace.clone(),
            seen: 0,
            reset: ResetReason::FirstObservation,
        })
    })?;
    let mut expected_hash = Sha256::new();
    let mut expected_count = 0_u64;
    let mut invalid_count = 0_u64;
    let mut invalid_frames = 0_u64;
    let mut resets = BTreeMap::<String, u64>::new();
    let mut checked_frames = Vec::new();
    for frame in frames {
        let before = trace.borrow().count;
        let mut count = 0;
        if let Some(samples) = frame.canonical() {
            let validity = samples.validity();
            let first = validity
                .valid_from_output_sample_index
                .unwrap_or(samples.values().len());
            let values = samples
                .values()
                .get(first..)
                .ok_or("invalid canonical mask")?;
            if values.len() != validity.valid_sample_count {
                return Err("canonical valid count mismatch".into());
            }
            count = u64::try_from(values.len())?;
            invalid_count += u64::try_from(first)?;
            invalid_frames += u64::from(values.is_empty());
            for vector in values {
                expected_hash.update(vector.z_up.to_bits().to_le_bytes());
            }
        }
        expected_count += count;
        let timing = frame.timing_breakdown()?;
        let clock = ManualClock::new(
            ServerReceiptTimestamp::new(timing.processing_completed_at_utc),
            timing.processing_completed_at_monotonic,
        );
        let outcome = processor.observe(frame, &clock)?;
        if !outcome.candidates().is_empty() || !outcome.picks().is_empty() {
            return Err("consumption probe emitted a scientific product".into());
        }
        let actual = trace.borrow();
        if actual.count - before != count
            || actual.count != expected_count
            || actual.hash.clone().finalize() != expected_hash.clone().finalize()
        {
            return Err("station consumer differs from exact canonical valid suffix".into());
        }
        for reason in outcome.resets() {
            *resets.entry(reason.as_str().to_owned()).or_default() += 1;
        }
        let window = &frame.component_window().summary().window_timing_basis;
        checked_frames.push(json!({"group":frame.component_window().summary().group,
            "window_index":window.window_index,"expected_values":count,"observed_values":actual.count-before,
            "precision_continuity":outcome.precision_continuity()}));
    }
    let statistics = processor.statistics();
    if statistics.samples_observed != expected_count
        || statistics.invalid_canonical_samples_skipped != invalid_count
        || statistics.frames_without_valid_canonical_samples != invalid_frames
    {
        return Err("station consumer loss/validity accounting differs".into());
    }
    Ok(
        json!({"interval_id":interval_id,"pass":true,"statistics":statistics,
        "valid_vertical_values":expected_count,"invalid_values_skipped":invalid_count,
        "vertical_sample_bits_sha256":eew_domain::ContentHash::from_bytes(trace.borrow().hash.clone().finalize().into()).to_hex(),
        "reset_dispositions":resets,"frames":checked_frames,
        "clock_boundary":"upstream synthetic preprocessing completion used as zero-handoff/zero-compute probe clock; no observed UTC or latency qualification"}),
    )
}
