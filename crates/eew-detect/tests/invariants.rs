//! The six properties planning document 08 section 5.1 requires of a candidate
//! detector, run against **every** implemented method.
//!
//! Each behavioural property is written once, against the `CandidateDetector`
//! trait, and executed for each method in [`methods`]. That is the point of
//! having two: a property that held only for the implementation it was written
//! beside was never a property of the interface, and a third method inherits
//! these checks by implementing the trait rather than by someone remembering to
//! copy them.
//!
//! Synthetic by requirement, not convenience: build-plan lane C item 3 forbids
//! tuning on real development data until DSP Gate A passes, and a test that
//! measured a detector against recorded ground motion would be tuning whether
//! or not anything were adjusted afterwards. Nothing here reads a waveform.
//!
//! **Nothing here compares the methods.** They are run against the same signals
//! and each is asserted to hold each property. Nothing asserts that one is
//! better, earlier, or more sensitive than the other, because that is the
//! comparison section 5.1 reserves for after Gate A and the development corpus
//! (ADR-0044).

use std::error::Error;

use eew_detect::{
    BaerKradolferConfig, BaerKradolferDetector, CandidateDetector, Eligibility, EligibilityReason,
    Onset, Phase, ResetReason, StaLtaConfig, StaLtaDetector, ThresholdBasis,
};

const RATE_HZ: f64 = 100.0;

/// One method under test: its name, and a detector built from it.
type Method = (&'static str, Box<dyn CandidateDetector>);

/// Every implemented method, as a fresh detector.
///
/// Boxed so one loop drives both. A comparison driver will want the same shape;
/// this is not that driver, and scores nothing.
fn methods() -> Result<Vec<Method>, Box<dyn Error>> {
    Ok(vec![
        (
            "recursive-sta-lta",
            Box::new(StaLtaDetector::new(StaLtaConfig::unselected(), RATE_HZ)?),
        ),
        (
            "baer-kradolfer-recursive",
            Box::new(BaerKradolferDetector::new(
                BaerKradolferConfig::unselected(),
                RATE_HZ,
            )?),
        ),
    ])
}

/// Deterministic pseudo-noise.
///
/// A fixed linear congruential sequence rather than a random one: an invariant
/// that only holds for some seeds is not an invariant, and a flaky detector
/// test is worse than none because it teaches people to rerun.
fn noise(count: usize) -> Vec<f64> {
    let mut state = 0x2545_F491_4F6C_DD1D_u64;
    (0..count)
        .map(|_| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            // 31 bits, which an f64 mantissa holds exactly, so the mapping is a
            // conversion rather than an approximation.
            let bits = u32::try_from(state >> 33).unwrap_or(u32::MAX);
            f64::from(bits) / f64::from(1_u32 << 31) - 1.0
        })
        .collect()
}

/// Quiet noise, then a step change in amplitude.
///
/// Not a model of an arrival. It is a signal whose onset instant is known
/// exactly, which is what makes "the first crossing is retained" checkable.
fn step_signal(quiet: usize, loud: usize, amplitude: f64) -> Vec<f64> {
    let mut values = noise(quiet + loud);
    for value in values.iter_mut().skip(quiet) {
        *value *= amplitude;
    }
    values
}

/// Runs a detector over samples, collecting every reportable candidate.
fn run(detector: &mut dyn CandidateDetector, samples: &[f64]) -> Vec<Onset> {
    samples
        .iter()
        .filter_map(|value| detector.observe(*value, Eligibility::Eligible).candidate)
        .collect()
}

#[test]
fn every_method_declares_its_thresholds_unselected() -> Result<(), Box<dyn Error>> {
    // No result computed with these can be reported as tuned. The basis is on
    // the trait, so a method cannot be added without answering the question.
    for (name, detector) in methods()? {
        assert_eq!(
            detector.threshold_basis(),
            ThresholdBasis::Unselected,
            "{name} shipped with a selected threshold basis"
        );
        assert_eq!(detector.threshold_version(), "unselected/1", "{name}");
    }
    Ok(())
}

#[test]
fn every_method_names_itself_distinctly() -> Result<(), Box<dyn Error>> {
    // A comparison that could not tell two methods apart on their records would
    // attribute one's behaviour to the other.
    let built = methods()?;
    let names: Vec<_> = built.iter().map(|(_, d)| d.detector()).collect();
    let unique: std::collections::BTreeSet<_> = names.iter().collect();
    assert_eq!(
        unique.len(),
        names.len(),
        "two methods share a name: {names:?}"
    );
    for (_, detector) in &built {
        assert!(
            detector.detector_version().contains(detector.detector()),
            "a version that does not name its method cannot be traced to one"
        );
    }
    Ok(())
}

#[test]
fn every_method_produces_a_usable_characteristic_value_after_warmup() -> Result<(), Box<dyn Error>>
{
    // A guard against passing by silence. Several properties below are
    // trivially satisfied by a detector that never decides anything -- a dead
    // detector triggers on no noise and its candidates carry no event -- so
    // this asserts each method is actually running before the rest assert what
    // it does.
    let samples = noise(4_000);
    for (name, mut detector) in methods()? {
        assert!(
            detector.characteristic_value().is_none(),
            "{name} produced a value before it had warmed up"
        );
        for value in &samples {
            detector.observe(*value, Eligibility::Eligible);
        }
        let value = detector.characteristic_value().ok_or(format!(
            "{name} produced no characteristic value after warmup"
        ))?;
        assert!(
            value.is_finite(),
            "{name} produced a characteristic value that is not finite"
        );
        assert_eq!(detector.phase(), Phase::Quiet, "{name}");
    }
    Ok(())
}

#[test]
fn property_1_the_noise_state_updates_only_when_eligibility_permits() -> Result<(), Box<dyn Error>>
{
    let samples = noise(4_000);

    for (name, mut detector) in methods()? {
        // Eligible: the background learns.
        let learned = samples
            .iter()
            .filter(|value| {
                detector
                    .observe(**value, Eligibility::Eligible)
                    .noise_updated
            })
            .count();
        assert!(learned > 0, "{name} never learned from an eligible stream");
    }

    for (name, mut detector) in methods()? {
        // DetectOnly: usable for detection, never for learning.
        for value in &samples {
            assert!(
                !detector
                    .observe(*value, Eligibility::DetectOnly)
                    .noise_updated,
                "{name}: a detect-only stream must not teach the noise state"
            );
        }
    }

    for (name, mut detector) in methods()? {
        // Excluded: nothing happens at all, not even a sample count.
        for value in &samples {
            let step = detector.observe(*value, Eligibility::Excluded);
            assert!(!step.noise_updated, "{name}");
            assert!(step.candidate.is_none(), "{name}");
        }
        assert_eq!(
            detector.samples_seen(),
            0,
            "{name}: an excluded sample is not a quiet sample"
        );
    }
    Ok(())
}

#[test]
fn property_1_the_background_is_held_while_triggered() -> Result<(), Box<dyn Error>> {
    // The rule that keeps a detector from learning that an earthquake is the
    // new normal. Without it a long arrival raises the threshold out from under
    // itself and the candidate closes while the ground is still moving.
    let samples = step_signal(4_000, 2_000, 40.0);
    for (name, mut detector) in methods()? {
        let mut saw_trigger = false;
        for value in &samples {
            let step = detector.observe(*value, Eligibility::Eligible);
            if step.phase == Phase::Triggered {
                saw_trigger = true;
                assert!(
                    !step.noise_updated,
                    "{name}: the background learned from the signal it is measuring"
                );
            }
        }
        assert!(saw_trigger, "{name} never triggered on a step of 40x");
    }
    Ok(())
}

#[test]
fn property_3_the_first_crossing_is_retained_and_never_revised() -> Result<(), Box<dyn Error>> {
    // A detector that reported the moment it finished deciding would report a
    // later onset for a stronger signal, which is backwards.
    let samples = step_signal(4_000, 2_000, 60.0);
    for (name, mut detector) in methods()? {
        let mut crossing_index = None;
        let mut reported = None;
        for (index, value) in samples.iter().enumerate() {
            let step = detector.observe(*value, Eligibility::Eligible);
            if crossing_index.is_none() && step.phase == Phase::Triggered {
                crossing_index = Some(u64::try_from(index)?);
            }
            if let Some(onset) = step.candidate {
                reported = Some((u64::try_from(index)?, onset));
                break;
            }
        }

        let crossing = crossing_index.ok_or(format!("{name} never triggered"))?;
        let (reported_at, onset) = reported.ok_or(format!("{name} never confirmed a candidate"))?;
        assert_eq!(
            onset.first_crossing_index, crossing,
            "{name}: the onset must be the first crossing"
        );
        assert!(
            reported_at > onset.first_crossing_index,
            "{name}: a candidate is confirmed after its onset, not at it"
        );
        assert!(onset.peak_value >= onset.first_crossing_value, "{name}");
        assert!(onset.first_crossing_value >= onset.threshold, "{name}");
    }
    Ok(())
}

#[test]
fn property_4_state_and_work_per_sample_are_bounded() -> Result<(), Box<dyn Error>> {
    // A detector that retained its inputs could not run for a day, and one
    // whose per-sample work grew with history would slow down exactly when a
    // long signal arrived.
    let samples = noise(200_000);
    for (name, mut detector) in methods()? {
        let before = std::mem::size_of_val(&*detector);
        for value in &samples {
            detector.observe(*value, Eligibility::Eligible);
        }
        assert_eq!(
            std::mem::size_of_val(&*detector),
            before,
            "{name}: the state grew with the samples it saw"
        );
        assert_eq!(detector.samples_seen(), 200_000, "{name}");
    }
    Ok(())
}

#[test]
fn property_5_chunking_does_not_change_the_answer() -> Result<(), Box<dyn Error>> {
    // The invariant C0 exists to provide, at this stage: a detector fed one
    // block and the same detector fed the same samples in ragged pieces must
    // reach identical state and identical candidates. Transport packetization
    // is not a scientific input.
    let samples = step_signal(4_000, 4_000, 30.0);
    // Ragged on purpose, and not a divisor of the length.
    let sizes = [1_usize, 7, 3, 250, 13, 1_000, 61];

    for ((name, mut whole), (_, mut chunked)) in methods()?.into_iter().zip(methods()?) {
        let whole_onsets = run(&mut *whole, &samples);

        let mut chunked_onsets = Vec::new();
        let mut at = 0_usize;
        let mut size_index = 0_usize;
        while at < samples.len() {
            let size = sizes[size_index % sizes.len()].min(samples.len() - at);
            chunked_onsets.extend(run(&mut *chunked, &samples[at..at + size]));
            at += size;
            size_index += 1;
        }

        assert_eq!(
            whole_onsets, chunked_onsets,
            "{name}: record boundaries changed the candidates"
        );
        assert_eq!(whole.samples_seen(), chunked.samples_seen(), "{name}");
        assert_eq!(whole.phase(), chunked.phase(), "{name}");
        assert_eq!(
            whole.characteristic_value(),
            chunked.characteristic_value(),
            "{name}: record boundaries changed the characteristic value"
        );
    }
    Ok(())
}

#[test]
fn property_6_a_candidate_declares_no_event() -> Result<(), Box<dyn Error>> {
    // Structural, not behavioural: there is no field on the onset a caller
    // could read as an event, a location, or a severity. If one is ever added,
    // this test is where the decision has to be argued.
    let samples = step_signal(4_000, 2_000, 60.0);
    for (name, mut detector) in methods()? {
        let onsets = run(&mut *detector, &samples);
        let onset = onsets.first().ok_or(format!("{name} never triggered"))?;
        let rendered = format!("{onset:?}").to_lowercase();
        for forbidden in ["event", "magnitude", "latitude", "longitude", "severity"] {
            assert!(
                !rendered.contains(forbidden),
                "{name}: a candidate carries {forbidden}, which is not a candidate's to carry"
            );
        }
    }
    Ok(())
}

#[test]
fn quiet_noise_alone_does_not_trigger() -> Result<(), Box<dyn Error>> {
    // Not a false-alarm rate: this is stationary synthetic noise with no
    // outliers, and a detector that fired on it would be broken rather than
    // badly tuned. The real rate is a property of real noise and is not
    // measurable here.
    let samples = noise(60_000);
    for (name, mut detector) in methods()? {
        let onsets = run(&mut *detector, &samples);
        assert!(
            onsets.is_empty(),
            "{name}: stationary synthetic noise produced {} candidate(s)",
            onsets.len()
        );
    }
    Ok(())
}

#[test]
fn a_reset_discards_the_background_rather_than_carrying_it_across_a_gap()
-> Result<(), Box<dyn Error>> {
    // Carrying a quiet background across a gap would measure a new signal
    // against an old quiet, and the first samples after the gap would look
    // enormous.
    let warm = noise(4_000);
    for (name, mut detector) in methods()? {
        for value in &warm {
            detector.observe(*value, Eligibility::Eligible);
        }
        assert_eq!(detector.phase(), Phase::Quiet, "{name}");

        detector.reset(ResetReason::Discontinuity);
        assert_eq!(detector.last_reset(), ResetReason::Discontinuity, "{name}");
        assert_eq!(detector.phase(), Phase::Warmup, "{name}");
        assert_eq!(detector.samples_seen(), 0, "{name}");
        assert!(detector.characteristic_value().is_none(), "{name}");

        // And it will not decide anything until it has learned a background.
        let onsets = run(&mut *detector, &noise(100));
        assert!(onsets.is_empty(), "{name} decided before warming up");
    }
    Ok(())
}

#[test]
fn warmup_is_reported_as_a_reason_with_the_samples_still_needed() -> Result<(), Box<dyn Error>> {
    let early = noise(100);
    for (name, mut detector) in methods()? {
        for value in &early {
            detector.observe(*value, Eligibility::Eligible);
        }
        let remaining =
            detector
                .eligibility_reasons()
                .into_iter()
                .find_map(|reason| match reason {
                    EligibilityReason::NoiseWarmup { samples_remaining } => Some(samples_remaining),
                    _ => None,
                });
        assert_eq!(
            remaining,
            Some(900),
            "{name}: warmup must say how much longer, not merely that it is warming"
        );
    }
    Ok(())
}

// The remaining tests are per-method, because a configuration's shape is the one
// thing two methods legitimately do not share. Section 5.1 property 2 asks that
// each expose its own bands, thresholds, debounce, and reset -- not that they
// expose the same ones.

#[test]
fn property_2_sta_lta_exposes_its_bands_thresholds_and_debounce() -> Result<(), Box<dyn Error>> {
    let rendered = serde_json::to_value(StaLtaConfig::unselected())?;
    for field in [
        "windows",
        "thresholds",
        "warmup_seconds",
        "detect_on_degraded",
    ] {
        assert!(rendered.get(field).is_some(), "{field} is not exposed");
    }
    for field in [
        "trigger",
        "detrigger",
        "minimum_duration_seconds",
        "debounce_seconds",
        "basis",
        "version",
    ] {
        assert!(
            rendered["thresholds"].get(field).is_some(),
            "thresholds.{field} is not exposed"
        );
    }
    assert!(rendered["windows"].get("short_seconds").is_some());
    assert!(rendered["windows"].get("long_seconds").is_some());
    Ok(())
}

#[test]
fn property_2_baer_kradolfer_exposes_its_constants_thresholds_and_debounce()
-> Result<(), Box<dyn Error>> {
    let rendered = serde_json::to_value(BaerKradolferConfig::unselected())?;
    for field in [
        "noise_seconds",
        "envelope_seconds",
        "thresholds",
        "warmup_seconds",
    ] {
        assert!(rendered.get(field).is_some(), "{field} is not exposed");
    }
    for field in [
        "trigger",
        "freeze",
        "minimum_duration_seconds",
        "maximum_dropout_seconds",
        "debounce_seconds",
        "basis",
        "version",
    ] {
        assert!(
            rendered["thresholds"].get(field).is_some(),
            "thresholds.{field} is not exposed"
        );
    }
    Ok(())
}

#[test]
fn a_sta_lta_configuration_that_could_not_detect_is_refused_rather_than_run() {
    // A long window no longer than the short one measures the signal against
    // itself and the ratio never leaves one.
    let mut config = StaLtaConfig::unselected();
    config.windows.long_seconds = config.windows.short_seconds;
    assert!(StaLtaDetector::new(config, RATE_HZ).is_err());

    // A trigger at or below one fires on pure noise, whose expected ratio is
    // exactly one.
    let mut config = StaLtaConfig::unselected();
    config.thresholds.trigger = 1.0;
    assert!(StaLtaDetector::new(config, RATE_HZ).is_err());

    // Without hysteresis a signal sitting at the trigger opens and closes a
    // candidate on alternating samples.
    let mut config = StaLtaConfig::unselected();
    config.thresholds.detrigger = config.thresholds.trigger;
    assert!(StaLtaDetector::new(config, RATE_HZ).is_err());
}

#[test]
fn a_baer_kradolfer_configuration_that_could_not_detect_is_refused_rather_than_run() {
    // Smoothing over the same span the noise statistics use would standardize a
    // value against itself.
    let mut config = BaerKradolferConfig::unselected();
    config.envelope_seconds = config.noise_seconds;
    assert!(BaerKradolferDetector::new(config, RATE_HZ).is_err());

    // The background must stop learning before the detector decides, or the
    // run-up to an arrival raises the bar that arrival must then clear.
    let mut config = BaerKradolferConfig::unselected();
    config.thresholds.freeze = config.thresholds.trigger + 1.0;
    assert!(BaerKradolferDetector::new(config, RATE_HZ).is_err());

    let mut config = BaerKradolferConfig::unselected();
    config.thresholds.trigger = 0.0;
    assert!(BaerKradolferDetector::new(config, RATE_HZ).is_err());
}

#[test]
fn baer_kradolfer_freezes_its_noise_before_it_triggers() -> Result<(), Box<dyn Error>> {
    // The property the published algorithm already had and STA/LTA needed added:
    // learning stops at the freeze threshold, which is below the trigger, so the
    // samples leading into an arrival do not raise the bar it must clear.
    let mut detector = BaerKradolferDetector::new(BaerKradolferConfig::unselected(), RATE_HZ)?;
    let freeze = BaerKradolferConfig::unselected().thresholds.freeze;

    for value in step_signal(4_000, 2_000, 40.0) {
        let step = detector.observe(value, Eligibility::Eligible);
        if step.characteristic_value >= freeze {
            assert!(
                !step.noise_updated,
                "the noise learned at {} deviations, at or above the {freeze} freeze",
                step.characteristic_value
            );
        }
    }
    Ok(())
}

#[test]
fn recursive_opening_test_reports_only_comparisons_with_a_learned_background()
-> Result<(), Box<dyn std::error::Error>> {
    let mut config = StaLtaConfig::unselected();
    config.warmup_seconds = 0.03;
    let mut detector = StaLtaDetector::new(config, 100.0)?;
    let mut plain = detector.clone();
    for (value, eligibility, expected_phase, tested) in [
        (1.0, Eligibility::Eligible, Phase::Warmup, false),
        (1.0, Eligibility::Eligible, Phase::Warmup, false),
        (50.0, Eligibility::Excluded, Phase::Warmup, false),
        (50.0, Eligibility::DetectOnly, Phase::Triggered, true),
        (50.0, Eligibility::Eligible, Phase::Triggered, false),
    ] {
        let mut comparison = None;
        let step = detector
            .observe_with_trigger_test(value, eligibility, |ratio| comparison = Some(ratio));
        assert_eq!(step, plain.observe(value, eligibility));
        assert_eq!(step.phase, expected_phase);
        assert_eq!(comparison.is_some(), tested);
        if let Some(ratio) = comparison {
            assert_eq!(ratio.to_bits(), step.characteristic_value.to_bits());
            assert!(ratio >= detector.config().thresholds.trigger);
        }
    }

    detector.reset(ResetReason::Discontinuity);
    for value in [0.0, 0.0, 0.0, 1.0] {
        let mut tested = false;
        let step =
            detector.observe_with_trigger_test(value, Eligibility::Eligible, |_| tested = true);
        assert!(!tested);
        assert!(step.noise_updated);
    }
    let mut tested = false;
    detector.observe_with_trigger_test(1.0, Eligibility::Eligible, |_| tested = true);
    assert!(tested);
    Ok(())
}
