//! Bounded development observation of actual qualified-count frames.
//! Neither method is selected, and no candidate is called a phase or false pick.

use std::{collections::BTreeMap, error::Error, fs, path::Path, time::Instant};

use eew_core::{
    HealthUseRecommendation, QualifiedCountContinuity, QualifiedCountDetectorInputFrame,
    QualifiedCountInitialization, QualifiedCountSourceOwnership,
};
use eew_detect::{
    CandidateDetector, Phase, ResetReason,
    baer_kradolfer::{Config as BaerConfig, Detector as BaerDetector},
    candidate::Eligibility,
    recursive_sta_lta::{Config as StaConfig, Detector as StaDetector},
};
use serde::Serialize;
use serde_json::{Value, json};

use super::super::super::{
    ConfiguredInterval, EventRichConfiguration, sha256_hex, write_result_to_path,
};
use super::super::{EVIDENCE_CLASS, PreparedInterval, process_qualified_count_prepared_observed};

const PERIOD: i64 = 10_000_000;

struct Method {
    detector: Box<dyn CandidateDetector>,
    config: Value,
    config_sha256: String,
    noise_updates: u64,
    warmup_samples: u64,
    requested_noise_updates: u64,
    requested_warmup_samples: u64,
    candidates: Vec<Value>,
}

impl Method {
    fn new(
        detector: impl CandidateDetector + 'static,
        config: Value,
    ) -> Result<Self, Box<dyn Error>> {
        let config_sha256 = sha256_hex(&serde_json::to_vec(&config)?);
        Ok(Self {
            detector: Box::new(detector),
            config,
            config_sha256,
            noise_updates: 0,
            warmup_samples: 0,
            requested_noise_updates: 0,
            requested_warmup_samples: 0,
            candidates: Vec::new(),
        })
    }
}

#[derive(Serialize)]
struct OwnerSpan {
    first_detector_index: u64,
    end_detector_index: u64,
    frame_ordinal: usize,
    first_source_index: u32,
    source: QualifiedCountSourceOwnership,
}

#[derive(Default, Serialize)]
struct ObservationRanges {
    phases: BTreeMap<&'static str, Vec<[usize; 2]>>,
    characteristic_unavailable: Vec<[usize; 2]>,
    noise_updates: Vec<[usize; 2]>,
}

impl ObservationRanges {
    fn record(&mut self, index: usize, phase: Phase, available: bool, noise_updated: bool) {
        let name = match phase {
            Phase::Warmup => "warmup",
            Phase::Quiet => "quiet",
            Phase::Triggered => "triggered",
            Phase::Debounce => "debounce",
        };
        append_index(self.phases.entry(name).or_default(), index);
        if !available {
            append_index(&mut self.characteristic_unavailable, index);
        }
        if noise_updated {
            append_index(&mut self.noise_updates, index);
        }
    }
}

fn append_index(ranges: &mut Vec<[usize; 2]>, index: usize) {
    if let Some(last) = ranges.last_mut()
        && last[1] == index
    {
        last[1] = index + 1;
    } else {
        ranges.push([index, index + 1]);
    }
}

struct Stream {
    methods: [Method; 2],
    origin: Option<i64>,
    next_frame: Option<i64>,
    basis_sha256: Option<String>,
    state_epoch: u64,
    owners: Vec<OwnerSpan>,
    frames: Vec<Value>,
    bases: BTreeMap<String, Value>,
    offered_ranges: Vec<(i64, i64)>,
    offered_samples: u64,
    requested_offered_samples: u64,
    requested_offered_ranges: Vec<(i64, i64)>,
    dsp_warmup_samples: u64,
    health_excluded_samples: u64,
    requested_health_excluded_samples: u64,
    detect_only_samples: u64,
    resets: u64,
}

impl Stream {
    fn new() -> Result<Self, Box<dyn Error>> {
        let sta = StaConfig::unselected();
        let baer = BaerConfig::unselected();
        Ok(Self {
            methods: [
                Method::new(StaDetector::new(sta.clone(), 100.0)?, json!(sta))?,
                Method::new(BaerDetector::new(baer.clone(), 100.0)?, json!(baer))?,
            ],
            origin: None,
            next_frame: None,
            basis_sha256: None,
            state_epoch: 0,
            owners: Vec::new(),
            frames: Vec::new(),
            bases: BTreeMap::new(),
            offered_ranges: Vec::new(),
            offered_samples: 0,
            requested_offered_samples: 0,
            requested_offered_ranges: Vec::new(),
            dsp_warmup_samples: 0,
            health_excluded_samples: 0,
            requested_health_excluded_samples: 0,
            detect_only_samples: 0,
            resets: 0,
        })
    }

    fn reset(&mut self) {
        for method in &mut self.methods {
            method.detector.reset(ResetReason::Discontinuity);
        }
        self.origin = None;
        self.owners.clear();
        self.state_epoch += 1;
        self.resets += 1;
    }

    fn observe(
        &mut self,
        frame: &QualifiedCountDetectorInputFrame,
        interval: &ConfiguredInterval,
    ) -> Result<(), Box<dyn Error>> {
        let summary = frame.summary();
        let basis = summary
            .basis
            .as_ref()
            .ok_or("candidate frame omits basis")?;
        let values = frame.values().ok_or("candidate frame omits values")?;
        let validity = summary.validity.ok_or("candidate frame omits validity")?;
        let basis_value = serde_json::to_value(basis)?;
        let basis_sha256 = sha256_hex(&serde_json::to_vec(&basis_value)?);
        self.bases
            .entry(basis_sha256.clone())
            .or_insert(basis_value);
        let start = summary.output_start_utc.unix_nanos();
        let end = summary.output_end_exclusive_utc.unix_nanos();
        let continuity_reset = !matches!(summary.continuity, QualifiedCountContinuity::Continuous);
        let time_reset = self.next_frame.is_some_and(|previous| previous != start);
        let basis_reset = self.basis_sha256.as_ref() != Some(&basis_sha256);
        if continuity_reset || time_reset || basis_reset {
            self.reset();
        }
        self.next_frame = Some(end);
        self.basis_sha256 = Some(basis_sha256.clone());
        let eligibility = match summary.health.detection_recommendation {
            HealthUseRecommendation::NoRestriction => Eligibility::Eligible,
            HealthUseRecommendation::Downweight => Eligibility::DetectOnly,
            HealthUseRecommendation::Exclude => Eligibility::Excluded,
        };
        let valid_from = validity.valid_from_sample_index.unwrap_or(values.len());
        let eligible_values = values
            .get(valid_from..)
            .ok_or("invalid eligible frame range")?;
        let valid_start = sample_time(start, u64::try_from(valid_from)?)?;
        let (requested_first, requested_end) =
            requested_range(valid_start, eligible_values.len(), interval);
        let requested_count = u64::try_from(requested_end - requested_first)?;
        self.dsp_warmup_samples += u64::try_from(valid_from)?;
        let frame_ordinal = self.frames.len();
        let mut observations = [ObservationRanges::default(), ObservationRanges::default()];
        self.frames.push(json!({
            "frame_ordinal": frame_ordinal,
            "interval_id": interval.interval_id,
            "start_unix_nanos": start, "end_exclusive_unix_nanos": end,
            "sample_count": values.len(), "validity": validity,
            "continuity": summary.continuity, "time_reset": time_reset,
            "basis_reset": basis_reset, "state_epoch": self.state_epoch,
            "basis_sha256": basis_sha256, "profile_id": summary.observed_profile_id,
            "health": summary.health, "eligibility": eligibility,
            "source_ownership": summary.source_ownership,
            "input_count_bits_sha256": summary.input_count_bits_sha256,
            "output_value_bits_sha256": summary.output_value_bits_sha256,
            "requested_valid_sample_count": requested_count,
            "detector_observations": observations,
        }));
        if eligibility == Eligibility::Excluded {
            self.health_excluded_samples += u64::try_from(eligible_values.len())?;
            self.requested_health_excluded_samples += requested_count;
            self.reset();
            return Ok(());
        }
        if eligible_values.is_empty() {
            return Ok(());
        }
        if eligibility == Eligibility::DetectOnly {
            self.detect_only_samples += u64::try_from(eligible_values.len())?;
        }
        let origin = *self.origin.get_or_insert(valid_start);
        let first_index = self.methods[0].detector.samples_seen();
        if self.methods[1].detector.samples_seen() != first_index
            || sample_time(origin, first_index)? != valid_start
        {
            return Err("candidate detector index/time grid diverged".into());
        }
        let count = u64::try_from(eligible_values.len())?;
        self.owners.push(OwnerSpan {
            first_detector_index: first_index,
            end_detector_index: first_index.checked_add(count).ok_or("index overflow")?,
            frame_ordinal,
            first_source_index: summary
                .source_ownership
                .source_first_index
                .checked_add(u32::try_from(valid_from)?)
                .ok_or("source index overflow")?,
            source: summary.source_ownership.clone(),
        });
        self.offered_ranges.push((valid_start, end));
        self.offered_samples += count;
        self.requested_offered_samples += requested_count;
        if requested_count != 0 {
            self.requested_offered_ranges.push((
                sample_time(valid_start, u64::try_from(requested_first)?)?,
                sample_time(valid_start, u64::try_from(requested_end)?)?,
            ));
        }
        for (offset, value) in eligible_values.iter().enumerate() {
            if !value.is_finite() {
                return Err("non-finite candidate input".into());
            }
            let latest_index = first_index
                .checked_add(u64::try_from(offset)?)
                .ok_or("index overflow")?;
            let requested = requested_first <= offset && offset < requested_end;
            for (method, observation) in self.methods.iter_mut().zip(&mut observations) {
                let step = method.detector.observe(*value, eligibility);
                observation.record(
                    valid_from + offset,
                    step.phase,
                    method.detector.characteristic_value().is_some(),
                    step.noise_updated,
                );
                method.noise_updates += u64::from(step.noise_updated);
                method.warmup_samples += u64::from(step.phase == Phase::Warmup);
                method.requested_noise_updates += u64::from(requested && step.noise_updated);
                method.requested_warmup_samples +=
                    u64::from(requested && step.phase == Phase::Warmup);
                if let Some(onset) = step.candidate {
                    let owner = self
                        .owners
                        .iter()
                        .rev()
                        .find(|span| {
                            span.first_detector_index <= onset.first_crossing_index
                                && onset.first_crossing_index < span.end_detector_index
                        })
                        .ok_or("candidate first crossing has no source owner")?;
                    let source_index = u64::from(owner.first_source_index)
                        .checked_add(onset.first_crossing_index - owner.first_detector_index)
                        .ok_or("candidate source index overflow")?;
                    method.candidates.push(json!({
                        "state_epoch": self.state_epoch,
                        "frame_ordinal": frame_ordinal,
                        "basis_sha256": basis_sha256,
                        "eligibility": eligibility,
                        "first_sample_used_unix_nanos": origin,
                        "first_crossing_unix_nanos": sample_time(origin, onset.first_crossing_index)?,
                        "latest_sample_used_unix_nanos": sample_time(origin, latest_index)?,
                        "first_crossing_index": onset.first_crossing_index,
                        "latest_sample_index": latest_index,
                        "first_crossing_value": onset.first_crossing_value,
                        "peak_value": onset.peak_value, "threshold": onset.threshold,
                        "first_crossing_frame_ordinal": owner.frame_ordinal,
                        "first_crossing_raw_record_sha256": owner.source.raw_record_sha256,
                        "first_crossing_source_index": source_index,
                        "emission_source_ownership": summary.source_ownership,
                        "reference_match": "unreviewed",
                        "first_crossing_within_requested_interval": within_interval(sample_time(origin, onset.first_crossing_index)?, interval),
                        "emission_within_requested_interval": within_interval(sample_time(origin, latest_index)?, interval),
                    }));
                }
            }
        }
        self.frames[frame_ordinal]["detector_observations"] = json!(observations);
        Ok(())
    }

    fn result(self) -> Result<Value, Box<dyn Error>> {
        let union_nanos = union_duration(self.offered_ranges)?;
        let requested_union_nanos = union_duration(self.requested_offered_ranges)?;
        let methods = self
            .methods
            .into_iter()
            .map(|method| {
                json!({
                    "detector": method.detector.detector(),
                    "detector_version": method.detector.detector_version(),
                    "configuration": method.config, "configuration_sha256": method.config_sha256,
                    "threshold_basis": method.detector.threshold_basis(),
                    "threshold_version": method.detector.threshold_version(),
                    "noise_updates": method.noise_updates,
                    "noise_warmup_samples": method.warmup_samples,
                    "requested_noise_updates": method.requested_noise_updates,
                    "requested_noise_warmup_samples": method.requested_warmup_samples,
                    "requested_candidate_count": method.candidates.iter().filter(|candidate| candidate["emission_within_requested_interval"] == true).count(),
                    "candidate_count": method.candidates.len(), "candidates": method.candidates,
                })
            })
            .collect::<Vec<_>>();
        Ok(json!({
            "frames": self.frames, "input_bases": self.bases,
            "offered_samples": self.offered_samples,
            "requested_offered_samples": self.requested_offered_samples,
            "boundary_padding_offered_samples": self.offered_samples - self.requested_offered_samples,
            "requested_offered_interval_union_nanos": requested_union_nanos,
            "offered_interval_union_nanos": union_nanos,
            "offered_sample_duration_nanos": self.offered_samples.checked_mul(u64::try_from(PERIOD)?).ok_or("exposure overflow")?,
            "dsp_warmup_samples": self.dsp_warmup_samples,
            "health_excluded_samples": self.health_excluded_samples,
            "requested_health_excluded_samples": self.requested_health_excluded_samples,
            "detect_only_samples": self.detect_only_samples,
            "detector_resets": self.resets, "methods": methods,
        }))
    }
}

fn sample_time(origin: i64, index: u64) -> Result<i64, Box<dyn Error>> {
    origin
        .checked_add(
            i64::try_from(index)?
                .checked_mul(PERIOD)
                .ok_or("sample time overflow")?,
        )
        .ok_or_else(|| "sample time overflow".into())
}

fn within_interval(time: i64, interval: &ConfiguredInterval) -> bool {
    interval.start_unix_nanos <= time && time < interval.end_exclusive_unix_nanos
}

fn requested_range(start: i64, count: usize, interval: &ConfiguredInterval) -> (usize, usize) {
    let index = |boundary: i64| {
        let difference = (i128::from(boundary) - i128::from(start)).max(0);
        let ceil = (difference + i128::from(PERIOD) - 1) / i128::from(PERIOD);
        usize::try_from(ceil).unwrap_or(usize::MAX).min(count)
    };
    (
        index(interval.start_unix_nanos),
        index(interval.end_exclusive_unix_nanos),
    )
}

fn union_duration(mut ranges: Vec<(i64, i64)>) -> Result<u64, Box<dyn Error>> {
    ranges.sort_unstable();
    let mut previous: Option<(i64, i64)> = None;
    let mut total = 0_u64;
    for (start, end) in ranges {
        if end < start {
            return Err("negative exposure range".into());
        }
        match previous {
            Some((first, last)) if start <= last => previous = Some((first, last.max(end))),
            Some((first, last)) => {
                total = total
                    .checked_add(u64::try_from(last - first)?)
                    .ok_or("exposure overflow")?;
                previous = Some((start, end));
            }
            None => previous = Some((start, end)),
        }
    }
    if let Some((first, last)) = previous {
        total = total
            .checked_add(u64::try_from(last - first)?)
            .ok_or("exposure overflow")?;
    }
    Ok(total)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run(
    prepared: Vec<PreparedInterval>,
    expected_counts: &BTreeMap<String, u64>,
    configuration: &EventRichConfiguration,
    configuration_sha256: &str,
    request_sha256: &str,
    plan: &Value,
    output: &Path,
) -> Result<(), Box<dyn Error>> {
    let started = Instant::now();
    let mut streams = BTreeMap::<String, Stream>::new();
    let processed = process_qualified_count_prepared_observed(
        prepared,
        expected_counts,
        QualifiedCountInitialization::FirstSampleAnchor,
        true,
        &mut |frame, prepared_interval| {
            let source = frame.summary().health.canonical_source.clone();
            if !streams.contains_key(&source) {
                streams.insert(source.clone(), Stream::new()?);
            }
            streams
                .get_mut(&source)
                .ok_or("candidate stream absent")?
                .observe(frame, &prepared_interval.interval)
        },
    )?;
    let upstream = processed
        .into_iter()
        .map(|stream| {
            json!({
                "fdsn": stream.fdsn, "valid_samples": stream.valid_samples,
                "passband_design": stream.passband_design, "statistics": stream.product_statistics,
            })
        })
        .collect::<Vec<_>>();
    let streams = streams
        .into_iter()
        .map(|(source, stream)| stream.result().map(|result| (source, result)))
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    let result = json!({
        "schema_version": "eew.qualified-count-candidate-development/2",
        "development_only": true, "registered_experiment_run": false,
        "evidence_class": EVIDENCE_CLASS,
        "configuration_sha256": configuration_sha256,
        "development_request_sha256": request_sha256,
        "receipt_sha256": configuration.corpus.acquisition_receipt_sha256,
        "miniseed_parser_identity": eew_ingest::MiniSeedAdmissionProfile::CurrentV2.parser_identity(),
        "input_pipeline_identity": eew_core::QUALIFIED_COUNT_DEVELOPMENT_INPUT_IDENTITY,
        "intervals": configuration.intervals,
        "value_domain": "digital_counts", "native_sample_rate_hz": 100,
        "boundary_padding": "whole selected records; frame times retain actual bounds",
        "candidate_sample_time_boundary": "filtered detector inputs; upstream conditioning prehistory remains in input_bases",
        "detector_observation_boundary": "post-observe phase and characteristic availability at each recorded sample; no future samples consumed",
        "clock_boundary": "sample headers; injected preprocessing clock; measured offline elapsed only",
        "offline_elapsed_nanos": started.elapsed().as_nanos(),
        "plan": plan, "upstream": upstream, "streams": streams,
        "network_access": false, "protected_access": false,
        "public_redistribution_authorized": false,
        "scientific_detector_selection": false, "phase_picking": false,
        "false_pick_rate_assessed": false, "warning_capability": false,
    });
    let bytes = serde_json::to_vec(&result)?;
    if bytes.len() > configuration.maximum_result_bytes {
        return Err("candidate result exceeds configured byte bound".into());
    }
    fs::create_dir(output)?;
    write_result_to_path(&output.join("result.json"), &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exposure_union_does_not_count_overlap_twice_or_fill_gaps() -> Result<(), Box<dyn Error>> {
        assert_eq!(union_duration(vec![(20, 30), (0, 10), (5, 15)])?, 25);
        assert_eq!(union_duration(vec![(0, 10), (10, 20)])?, 20);
        assert!(union_duration(vec![(10, 5)]).is_err());
        Ok(())
    }

    #[test]
    fn sample_time_preserves_native_phase_and_refuses_overflow() -> Result<(), Box<dyn Error>> {
        assert_eq!(sample_time(8_300_000, 137)?, 1_378_300_000);
        assert!(sample_time(i64::MAX, 1).is_err());
        assert!(sample_time(0, u64::MAX).is_err());
        Ok(())
    }

    #[test]
    fn requested_range_censors_record_padding_on_the_native_grid() {
        let interval = ConfiguredInterval {
            interval_id: "test".to_owned(),
            start_unix_nanos: 20_000_000,
            end_exclusive_unix_nanos: 50_000_000,
        };
        assert_eq!(requested_range(8_300_000, 8, &interval), (2, 5));
        assert_eq!(requested_range(8_300_000, 3, &interval), (2, 3));
        assert_eq!(requested_range(100_000_000, 8, &interval), (0, 0));
    }

    #[test]
    fn observation_ranges_keep_disjoint_states_and_unavailable_scores() {
        let mut ranges = ObservationRanges::default();
        ranges.record(7, Phase::Warmup, false, true);
        ranges.record(8, Phase::Warmup, false, false);
        ranges.record(9, Phase::Quiet, true, true);
        ranges.record(11, Phase::Quiet, false, false);
        assert_eq!(ranges.phases["warmup"], [[7, 9]]);
        assert_eq!(ranges.phases["quiet"], [[9, 10], [11, 12]]);
        assert_eq!(ranges.characteristic_unavailable, [[7, 9], [11, 12]]);
        assert_eq!(ranges.noise_updates, [[7, 8], [9, 10]]);
    }
}
