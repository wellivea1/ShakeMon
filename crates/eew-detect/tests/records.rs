//! The record contracts from planning document 08 sections 3.1 and 3.2.
//!
//! What is under test is that each record can describe its own production
//! honestly, and refuses to describe it dishonestly. A record that could claim
//! an event, hide why it was restricted, or force a phase label onto an
//! uncertain arrival would be worse than no record, because it would be counted.

use std::error::Error;

use eew_detect::candidate::CandidateError;
use eew_detect::pick::PickError;
use eew_detect::{
    CandidateLatency, ComponentEvidence, DETECTION_CANDIDATE_SCHEMA, DETECTION_CANDIDATE_SCHEMA_V1,
    DETECTION_CANDIDATE_SCHEMA_V2, DetectionCandidate, DetectorIdentity, Eligibility,
    EligibilityReason, InputCondition, InputLineage, OnsetUncertainty, PHASE_PICK_SCHEMA,
    PHASE_PICK_SCHEMA_V1, PHASE_PICK_SCHEMA_V2, PhaseFamily, PhasePick, PickConfidence, PickState,
    PickerIdentity, Polarity, RefinerIdentity, StationMonotonicBoundaries, StationProcessingTiming,
    StationUtcBoundaries, StreamIdentity, ThresholdBasis,
};
use eew_domain::{DurationNanos, MonotonicTimestamp, UtcTimestamp};

const ORIGIN_NANOS: i64 = 1_484_006_400_000_000_000;

fn utc(offset_nanos: i64) -> Result<UtcTimestamp, Box<dyn Error>> {
    Ok(UtcTimestamp::from_unix_nanos(ORIGIN_NANOS + offset_nanos)?)
}

fn station_timing() -> Result<StationProcessingTiming, Box<dyn Error>> {
    Ok(StationProcessingTiming::from_boundaries(
        StationUtcBoundaries {
            preprocessing_started_at: utc(8_000_000_000)?,
            preprocessing_completed_at: utc(9_000_000_000)?,
            product_created_at: utc(10_000_000_000)?,
        },
        StationMonotonicBoundaries {
            first_observed_at: MonotonicTimestamp::from_nanos(0),
            preprocessing_started_at: MonotonicTimestamp::from_nanos(8_000_000_000),
            preprocessing_completed_at: MonotonicTimestamp::from_nanos(9_000_000_000),
            adapter_started_at: MonotonicTimestamp::from_nanos(9_500_000_000),
            product_created_at: MonotonicTimestamp::from_nanos(10_000_000_000),
        },
    )?)
}

fn candidate() -> Result<DetectionCandidate, Box<dyn Error>> {
    let timing = station_timing()?;
    Ok(DetectionCandidate {
        schema_version: DETECTION_CANDIDATE_SCHEMA.to_owned(),
        candidate_id: "candidate.1".to_owned(),
        stream: StreamIdentity {
            canonical_source: "FDSN:XF_TEST_00_H_H_Z".to_owned(),
            network: "XF".to_owned(),
            station: "TEST".to_owned(),
            provider: "test".to_owned(),
            metadata_epoch: "epoch.1".to_owned(),
            component: Some("Z".to_owned()),
            contributing_sources: vec!["FDSN:XF_TEST_00_H_H_Z".to_owned()],
        },
        detector: DetectorIdentity {
            detector: eew_detect::STA_LTA_DETECTOR.to_owned(),
            detector_version: eew_detect::STA_LTA_DETECTOR_VERSION.to_owned(),
            configuration_sha256: "0".repeat(64),
            threshold_version: "unselected/1".to_owned(),
            threshold_basis: Some(ThresholdBasis::Unselected),
        },
        first_sample_utc: utc(0)?,
        latest_sample_utc: utc(10_000_000_000)?,
        created_at_utc: utc(10_000_000_000)?,
        created_at_monotonic: MonotonicTimestamp::from_nanos(10_000_000_000),
        first_crossing_utc: utc(6_000_000_000)?,
        characteristic_value: 5.5,
        threshold: 4.0,
        peak_characteristic_value: 9.2,
        eligibility: Eligibility::Eligible,
        eligibility_reasons: Vec::new(),
        condition: InputCondition::default(),
        lineage: InputLineage {
            pipeline_identity: "eew-core/causal-detector-input-pipeline/1".to_owned(),
            unit: "counts".to_owned(),
            response_corrected: false,
            sample_rate_hz: 100.0,
            canonical_orientation: true,
            reset_reasons: Vec::new(),
            source_reference: None,
        },
        latency: CandidateLatency {
            observation_wait_nanos: Some(timing.arrival_to_product.duration.nanos()),
            preprocessing_nanos: Some(timing.preprocessing_compute.duration.nanos()),
            queue_nanos: Some(timing.adapter_handoff.duration.nanos()),
            compute_nanos: Some(timing.adapter_compute.duration.nanos()),
        },
        timing: Some(timing),
        declares_event: false,
        experimental: true,
        warning_capability: false,
    })
}

fn pick() -> Result<PhasePick, Box<dyn Error>> {
    let refinement_wait = DurationNanos::from_nanos(1_000_000_000);
    Ok(PhasePick {
        schema_version: PHASE_PICK_SCHEMA.to_owned(),
        pick_id: "pick.1".to_owned(),
        candidate_id: "candidate.1".to_owned(),
        picker: PickerIdentity {
            algorithm: "test".to_owned(),
            algorithm_version: "test/1".to_owned(),
            model_id: None,
            training_provenance: None,
            matching_version: "matching/1".to_owned(),
            debounce_version: "debounce/1".to_owned(),
            threshold_version: "unselected/1".to_owned(),
            threshold_basis: Some(ThresholdBasis::Unselected),
            refiner: Some(RefinerIdentity {
                algorithm: eew_detect::refine::METHOD.to_owned(),
                algorithm_version: eew_detect::refine::METHOD_VERSION.to_owned(),
                configuration_version: "unselected/1".to_owned(),
                threshold_basis: Some(ThresholdBasis::Unselected),
            }),
        },
        family: PhaseFamily::P,
        detailed_phase: None,
        onset_utc: utc(6_000_000_000)?,
        uncertainty: OnsetUncertainty::StandardDeviationSeconds { seconds: 0.08 },
        confidence: PickConfidence {
            score: 0.7,
            calibration_version: None,
        },
        polarity: Polarity::Undetermined,
        evidence: ComponentEvidence {
            vertical_available: true,
            ..ComponentEvidence::default()
        },
        state: PickState::Preliminary,
        state_reason: None,
        refinement_wait_nanos: Some(refinement_wait.nanos()),
        timing: Some(eew_detect::PickProcessingTiming::new(
            station_timing()?,
            refinement_wait,
        )),
        experimental: true,
        warning_capability: false,
    })
}

#[test]
fn a_complete_candidate_validates() -> Result<(), Box<dyn Error>> {
    candidate()?
        .validate()
        .expect("the reference record is coherent");
    Ok(())
}

#[test]
fn a_candidate_may_not_declare_an_event_or_a_warning() -> Result<(), Box<dyn Error>> {
    // Section 5.1 property 6, enforced on the record as well as in the
    // detector. Two places, because the record outlives the run that made it.
    let mut declaring = candidate()?;
    declaring.declares_event = true;
    assert_eq!(
        declaring.validate(),
        Err(CandidateError::DeclaresMoreThanACandidate)
    );

    let mut warning = candidate()?;
    warning.warning_capability = true;
    assert_eq!(
        warning.validate(),
        Err(CandidateError::DeclaresMoreThanACandidate)
    );
    Ok(())
}

#[test]
fn the_first_crossing_must_lie_inside_the_samples_it_was_found_in() -> Result<(), Box<dyn Error>> {
    let mut early = candidate()?;
    early.first_crossing_utc = utc(-1)?;
    assert_eq!(
        early.validate(),
        Err(CandidateError::CrossingOutsideSamples)
    );

    let mut late = candidate()?;
    late.first_crossing_utc = utc(10_000_000_001)?;
    assert_eq!(late.validate(), Err(CandidateError::CrossingOutsideSamples));
    Ok(())
}

#[test]
fn an_excluded_stream_cannot_have_produced_a_candidate() -> Result<(), Box<dyn Error>> {
    // Not a warning: a record that exists and says its stream was excluded is a
    // contradiction, and counting it would inflate a detection rate with
    // detections that were never permitted.
    let mut excluded = candidate()?;
    excluded.eligibility = Eligibility::Excluded;
    assert_eq!(
        excluded.validate(),
        Err(CandidateError::ExcludedStreamProducedACandidate)
    );
    Ok(())
}

#[test]
fn a_restricted_stream_must_say_why_it_was_restricted() -> Result<(), Box<dyn Error>> {
    let mut restricted = candidate()?;
    restricted.eligibility = Eligibility::DetectOnly;
    assert_eq!(
        restricted.validate(),
        Err(CandidateError::RestrictedWithoutReason)
    );

    restricted.eligibility_reasons = vec![EligibilityReason::HealthDegraded];
    restricted.validate().expect("a stated reason is enough");
    Ok(())
}

#[test]
fn a_peak_below_the_crossing_is_refused() -> Result<(), Box<dyn Error>> {
    // The peak is the largest value since the crossing, so it cannot be below
    // the value at the crossing. A record where it is has lost track of one of
    // the two.
    let mut incoherent = candidate()?;
    incoherent.peak_characteristic_value = incoherent.characteristic_value - 1.0;
    assert_eq!(
        incoherent.validate(),
        Err(CandidateError::PeakBelowCrossing)
    );
    Ok(())
}

#[test]
fn a_complete_pick_validates() -> Result<(), Box<dyn Error>> {
    pick()?
        .validate()
        .expect("the reference record is coherent");
    Ok(())
}

#[test]
fn an_indeterminate_phase_is_a_complete_answer() -> Result<(), Box<dyn Error>> {
    // Document 08 section 3.2: "The contract must allow an indeterminate
    // result. Forced P/S labels turn uncertainty into false certainty." A
    // picker that knows something arrived and not what it was has said
    // something true, and the record must accept it without complaint.
    let mut indeterminate = pick()?;
    indeterminate.family = PhaseFamily::Indeterminate;
    indeterminate
        .validate()
        .expect("an indeterminate pick is valid, not an error");
    Ok(())
}

#[test]
fn an_indeterminate_phase_cannot_carry_a_detailed_code() -> Result<(), Box<dyn Error>> {
    // Saying "I do not know which phase" and "it was Pn" at once is two
    // answers, and a consumer would have to guess which was meant.
    let mut contradictory = pick()?;
    contradictory.family = PhaseFamily::Indeterminate;
    contradictory.detailed_phase = Some("Pn".to_owned());
    assert_eq!(
        contradictory.validate(),
        Err(PickError::IndeterminateWithADetailedPhase)
    );
    Ok(())
}

#[test]
fn an_s_pick_needs_more_than_a_horizontal_peak() -> Result<(), Box<dyn Error>> {
    // Document 08 section 5.1 states this outright: "A horizontal-energy peak
    // alone is insufficient." The record enforces it rather than trusting the
    // picker to have followed it.
    let mut thin = pick()?;
    thin.family = PhaseFamily::S;
    thin.evidence = ComponentEvidence {
        vertical_available: true,
        horizontal_available: true,
        polarization_used: false,
        amplitude_evolution_used: false,
    };
    assert_eq!(thin.validate(), Err(PickError::SWithoutSufficientEvidence));

    thin.evidence.polarization_used = true;
    thin.validate()
        .expect("polarization evidence is sufficient");
    Ok(())
}

#[test]
fn a_calibrated_score_must_actually_be_a_probability() -> Result<(), Box<dyn Error>> {
    // An uncalibrated score is the method's own number and is not constrained.
    // One that claims a calibration version is claiming to be a probability,
    // and a probability outside zero to one is not one.
    let mut uncalibrated = pick()?;
    uncalibrated.confidence = PickConfidence {
        score: 42.0,
        calibration_version: None,
    };
    uncalibrated
        .validate()
        .expect("an uncalibrated score is the method's own number");

    let mut calibrated = pick()?;
    calibrated.confidence = PickConfidence {
        score: 42.0,
        calibration_version: Some("calibration/1".to_owned()),
    };
    assert_eq!(
        calibrated.validate(),
        Err(PickError::CalibratedScoreOutOfRange)
    );
    Ok(())
}

#[test]
fn a_zero_onset_uncertainty_is_refused() -> Result<(), Box<dyn Error>> {
    // Zero is a claim of perfect knowledge of an onset time. No picker has one,
    // and a downstream locator that believed it would weight this arrival
    // infinitely.
    let mut certain = pick()?;
    certain.uncertainty = OnsetUncertainty::StandardDeviationSeconds { seconds: 0.0 };
    assert_eq!(certain.validate(), Err(PickError::UnusableUncertainty));

    let mut interval = pick()?;
    interval.uncertainty = OnsetUncertainty::IntervalSeconds {
        earlier: 0.0,
        later: 0.0,
    };
    assert_eq!(interval.validate(), Err(PickError::UnusableUncertainty));

    // Unavailable is honest and permitted; zero is not.
    let mut unavailable = pick()?;
    unavailable.uncertainty = OnsetUncertainty::Unavailable;
    unavailable
        .validate()
        .expect("an absent uncertainty is honest");
    Ok(())
}

#[test]
fn a_withdrawn_pick_must_say_why() -> Result<(), Box<dyn Error>> {
    for state in [PickState::Retracted, PickState::Expired] {
        let mut withdrawn = pick()?;
        withdrawn.state = state;
        withdrawn.state_reason = None;
        assert_eq!(
            withdrawn.validate(),
            Err(PickError::WithdrawnWithoutReason),
            "{state:?} was withdrawn without a reason"
        );

        withdrawn.state_reason = Some("the candidate did not persist".to_owned());
        withdrawn.validate().expect("a stated reason is enough");
    }
    Ok(())
}

#[test]
fn a_pick_must_name_the_candidate_it_refines() -> Result<(), Box<dyn Error>> {
    // Required by document 08 section 3.2. A pick with no candidate cannot be
    // traced to the detection that produced it, so it cannot be evaluated
    // against the detector that produced that detection.
    let mut orphan = pick()?;
    orphan.candidate_id = String::new();
    assert_eq!(orphan.validate(), Err(PickError::NoCandidate));
    Ok(())
}

#[test]
fn both_records_serialize_with_their_schema_and_their_limits() -> Result<(), Box<dyn Error>> {
    let candidate = serde_json::to_value(candidate()?).expect("serializes");
    assert_eq!(
        candidate["schema_version"].as_str(),
        Some(DETECTION_CANDIDATE_SCHEMA)
    );
    assert_eq!(candidate["declares_event"].as_bool(), Some(false));
    assert_eq!(candidate["warning_capability"].as_bool(), Some(false));
    assert_eq!(candidate["experimental"].as_bool(), Some(true));

    let pick = serde_json::to_value(pick()?).expect("serializes");
    assert_eq!(pick["schema_version"].as_str(), Some(PHASE_PICK_SCHEMA));
    assert_eq!(pick["warning_capability"].as_bool(), Some(false));
    assert_eq!(pick["experimental"].as_bool(), Some(true));
    Ok(())
}

#[test]
fn current_records_round_trip_through_the_shared_reader() -> Result<(), Box<dyn Error>> {
    let candidate = candidate()?;
    let candidate_round_trip: DetectionCandidate =
        serde_json::from_value(serde_json::to_value(&candidate)?)?;
    assert_eq!(candidate_round_trip, candidate);
    candidate_round_trip.validate()?;

    let pick = pick()?;
    let pick_round_trip: PhasePick = serde_json::from_value(serde_json::to_value(&pick)?)?;
    assert_eq!(pick_round_trip, pick);
    pick_round_trip.validate()?;
    Ok(())
}

#[test]
fn immutable_version_one_payloads_remain_readable() -> Result<(), Box<dyn Error>> {
    let mut candidate = serde_json::to_value(candidate()?)?;
    candidate["schema_version"] = serde_json::Value::String(DETECTION_CANDIDATE_SCHEMA_V1.into());
    candidate["detector"]
        .as_object_mut()
        .ok_or("candidate detector must be an object")?
        .remove("threshold_basis");
    candidate["stream"]
        .as_object_mut()
        .ok_or("candidate stream must be an object")?
        .remove("contributing_sources");
    candidate
        .as_object_mut()
        .ok_or("candidate must be an object")?
        .remove("timing");
    let candidate: DetectionCandidate = serde_json::from_value(candidate)?;
    candidate.validate()?;
    assert_eq!(candidate.detector.threshold_basis, None);
    assert!(candidate.stream.contributing_sources.is_empty());

    let mut pick = serde_json::to_value(pick()?)?;
    pick["schema_version"] = serde_json::Value::String(PHASE_PICK_SCHEMA_V1.into());
    let picker = pick["picker"]
        .as_object_mut()
        .ok_or("picker identity must be an object")?;
    picker.remove("threshold_basis");
    picker.remove("refiner");
    pick.as_object_mut()
        .ok_or("pick must be an object")?
        .remove("timing");
    let pick: PhasePick = serde_json::from_value(pick)?;
    pick.validate()?;
    assert_eq!(pick.picker.threshold_basis, None);
    assert_eq!(pick.picker.refiner, None);
    Ok(())
}

#[test]
fn immutable_version_two_payloads_remain_readable() -> Result<(), Box<dyn Error>> {
    let mut candidate = serde_json::to_value(candidate()?)?;
    candidate["schema_version"] = serde_json::Value::String(DETECTION_CANDIDATE_SCHEMA_V2.into());
    candidate
        .as_object_mut()
        .ok_or("candidate must be an object")?
        .remove("timing");
    let candidate: DetectionCandidate = serde_json::from_value(candidate)?;
    candidate.validate()?;
    assert_eq!(candidate.timing, None);

    let mut pick = serde_json::to_value(pick()?)?;
    pick["schema_version"] = serde_json::Value::String(PHASE_PICK_SCHEMA_V2.into());
    pick.as_object_mut()
        .ok_or("pick must be an object")?
        .remove("timing");
    let pick: PhasePick = serde_json::from_value(pick)?;
    pick.validate()?;
    assert_eq!(pick.timing, None);
    Ok(())
}

#[test]
fn legacy_schema_ids_cannot_smuggle_current_timing() -> Result<(), Box<dyn Error>> {
    let mut candidate = candidate()?;
    candidate.schema_version = DETECTION_CANDIDATE_SCHEMA_V2.to_owned();
    assert_eq!(
        candidate.validate(),
        Err(CandidateError::TimingOnLegacySchema)
    );

    let mut pick = pick()?;
    pick.schema_version = PHASE_PICK_SCHEMA_V2.to_owned();
    assert_eq!(pick.validate(), Err(PickError::TimingOnLegacySchema));
    Ok(())
}

#[test]
fn current_timing_is_required_and_bound_to_legacy_fields() -> Result<(), Box<dyn Error>> {
    let mut missing_timing = candidate()?;
    missing_timing.timing = None;
    assert_eq!(
        missing_timing.validate(),
        Err(CandidateError::MissingTiming)
    );

    let mut candidate = candidate()?;
    candidate.latency.queue_nanos = None;
    assert!(matches!(
        candidate.validate(),
        Err(CandidateError::LegacyTimingMismatch {
            field: "queue_nanos",
            ..
        })
    ));

    let mut pick = pick()?;
    pick.refinement_wait_nanos = None;
    assert!(matches!(
        pick.validate(),
        Err(PickError::LegacyTimingMismatch { .. })
    ));
    Ok(())
}

#[test]
fn current_records_require_explicit_selection_provenance() -> Result<(), Box<dyn Error>> {
    let mut candidate = candidate()?;
    candidate.detector.threshold_basis = None;
    assert_eq!(
        candidate.validate(),
        Err(CandidateError::MissingThresholdBasis)
    );

    let mut pick = pick()?;
    pick.picker.threshold_basis = None;
    assert_eq!(pick.validate(), Err(PickError::MissingThresholdBasis));
    pick.picker.threshold_basis = Some(ThresholdBasis::Unselected);
    pick.picker.refiner = None;
    assert_eq!(pick.validate(), Err(PickError::MissingRefinerIdentity));
    Ok(())
}

#[test]
fn unknown_record_schemas_are_read_but_never_accepted() -> Result<(), Box<dyn Error>> {
    let mut candidate = candidate()?;
    candidate.schema_version = "eew.detection-candidate/99".to_owned();
    let candidate: DetectionCandidate = serde_json::from_value(serde_json::to_value(candidate)?)?;
    assert!(matches!(
        candidate.validate(),
        Err(CandidateError::UnsupportedSchema { .. })
    ));

    let mut pick = pick()?;
    pick.schema_version = "eew.phase-pick/99".to_owned();
    let pick: PhasePick = serde_json::from_value(serde_json::to_value(pick)?)?;
    assert!(matches!(
        pick.validate(),
        Err(PickError::UnsupportedSchema { .. })
    ));
    Ok(())
}
