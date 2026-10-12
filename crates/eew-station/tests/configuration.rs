//! Configuration changes must never reuse a physical candidate's provenance.
use std::error::Error;

use eew_detect::{
    BaerKradolferConfig, BaerKradolferDetector, CandidateDetector, Eligibility, ResetReason,
    StaLtaConfig, StaLtaDetector, ThresholdBasis,
};
use eew_station::StationProcessorConfig;

type AdapterMutation = (&'static str, fn(&mut StationProcessorConfig));

#[test]
fn every_adapter_setting_changes_the_configuration_identity() -> Result<(), Box<dyn Error>> {
    let base = StationProcessorConfig::unselected();
    let detector = StaLtaDetector::new(StaLtaConfig::unselected(), 50.0)?;
    let original = base.configuration_identity(&detector)?;
    assert_eq!(
        original, "2472998246568f5914c80ae6ff407e51ca8d65842b00103488bc9386eca915f9",
        "the configuration-v4 encoding for the /5 processor at 50 Hz changed"
    );
    // The /4 processor's 0f0de353... reference remains frozen in its report.
    // The encoding is unchanged; its bound compiled processor identity is /5.
    assert_eq!(original, base.clone().configuration_identity(&detector)?);
    let changes: &[AdapterMutation] = &[
        ("refinement pre", |c| c.refinement.pre_seconds = 1.1),
        ("refinement post", |c| c.refinement.post_seconds = 0.6),
        ("refinement variance", |c| {
            c.refinement.minimum_variance_ratio = 2.1
        }),
        ("refinement segment", |c| {
            c.refinement.minimum_segment_samples = 21
        }),
        ("refinement basis", |c| {
            c.refinement.basis = ThresholdBasis::Synthetic
        }),
        ("refinement version", |c| {
            c.refinement.version.push_str("-test")
        }),
        ("polarization", |c| c.polarization_seconds = 1.1),
        ("P rectilinearity", |c| {
            c.p_thresholds.minimum_rectilinearity = 0.75
        }),
        ("P horizontality", |c| {
            c.p_thresholds.maximum_horizontality = 0.25
        }),
        ("P amplitude", |c| {
            c.p_thresholds.minimum_amplitude_growth = 4.0
        }),
        ("P growth ratio", |c| {
            c.p_thresholds.maximum_horizontal_growth_ratio = 0.4
        }),
        ("P polarity", |c| {
            c.p_thresholds.minimum_polarity_amplitude_ratio += 0.1
        }),
        ("P basis", |c| {
            c.p_thresholds.basis = ThresholdBasis::Synthetic
        }),
        ("P version", |c| c.p_thresholds.version.push_str("-test")),
        ("S rectilinearity", |c| {
            c.s_thresholds.minimum_rectilinearity = 0.75
        }),
        ("S horizontality", |c| {
            c.s_thresholds.minimum_horizontality = 0.75
        }),
        ("S amplitude", |c| {
            c.s_thresholds.minimum_amplitude_growth = 4.0
        }),
        ("S growth ratio", |c| {
            c.s_thresholds.minimum_horizontal_growth_ratio = 2.5
        }),
        ("S basis", |c| {
            c.s_thresholds.basis = ThresholdBasis::Synthetic
        }),
        ("S version", |c| c.s_thresholds.version.push_str("-test")),
        ("station bound", |c| c.max_tracked_stations -= 1),
        ("pending bound", |c| c.max_pending_candidates -= 1),
    ];
    for (name, change) in changes {
        let mut changed = base.clone();
        change(&mut changed);
        assert_ne!(
            original,
            changed.configuration_identity(&detector)?,
            "{name}"
        );
    }
    Ok(())
}

#[test]
fn actual_detector_parameters_rate_and_method_are_bound_without_learned_state()
-> Result<(), Box<dyn Error>> {
    let adapter = StationProcessorConfig::unselected();
    let sta_config = StaLtaConfig::unselected();
    let baer_config = BaerKradolferConfig::unselected();
    let mut methods: Vec<Box<dyn CandidateDetector>> = vec![
        Box::new(StaLtaDetector::new(sta_config.clone(), 50.0)?),
        Box::new(BaerKradolferDetector::new(baer_config.clone(), 50.0)?),
    ];
    for (detector, expected) in methods.iter_mut().zip([
        serde_json::to_value(sta_config.clone())?,
        serde_json::to_value(baer_config.clone())?,
    ]) {
        let before = detector.configuration()?;
        assert_eq!(before.sample_rate_hz, 50.0);
        assert_eq!(before.parameters, expected);
        let original = adapter.configuration_identity(detector.as_ref())?;
        for _ in 0..600 {
            detector.observe(1.0, Eligibility::Eligible);
        }
        detector.reset(ResetReason::Requested);
        assert_eq!(before, detector.configuration()?);
        assert_eq!(original, adapter.configuration_identity(detector.as_ref())?);
    }
    let sta = StaLtaDetector::new(sta_config.clone(), 50.0)?;
    let original = adapter.configuration_identity(&sta)?;
    assert_ne!(
        original,
        adapter.configuration_identity(methods[1].as_ref())?
    );
    assert_ne!(
        original,
        adapter.configuration_identity(&StaLtaDetector::new(sta_config.clone(), 100.0)?)?
    );
    let mut changed = sta_config;
    changed.warmup_seconds += 1.0;
    assert_ne!(
        original,
        adapter.configuration_identity(&StaLtaDetector::new(changed, 50.0)?)?
    );
    let mut changed = baer_config;
    changed.thresholds.maximum_dropout_seconds += 0.1;
    assert_ne!(
        adapter.configuration_identity(methods[1].as_ref())?,
        adapter.configuration_identity(&BaerKradolferDetector::new(changed, 50.0)?)?
    );
    Ok(())
}

#[test]
fn invalid_refinement_is_refused_instead_of_hashed_as_null() -> Result<(), Box<dyn Error>> {
    let detector = StaLtaDetector::new(StaLtaConfig::unselected(), 50.0)?;
    for value in [f64::NAN, f64::INFINITY, 0.0] {
        let mut config = StationProcessorConfig::unselected();
        config.refinement.pre_seconds = value;
        assert!(config.configuration_identity(&detector).is_err());
    }
    Ok(())
}
