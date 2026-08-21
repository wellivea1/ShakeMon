//! The six properties planning document 08 section 5.1 requires of a candidate
//! detector, tested on synthetic signals only.
//!
//! Synthetic by requirement, not by convenience: build-plan lane C item 3
//! forbids tuning on real development data until DSP Gate A passes, and a test
//! that measured this detector against recorded ground motion would be tuning
//! whether or not anything was adjusted afterwards. Nothing here reads a
//! waveform. Every signal is generated in the test that uses it, from a formula
//! written down beside it.
//!
//! What these establish is that the state machine behaves as specified. They
//! establish nothing about detection performance, and cannot: a detector's
//! sensitivity and false-alarm rate are properties of real noise.

use std::error::Error;

use eew_detect::{
    Eligibility, EligibilityReason, Phase, ResetReason, StaLtaConfig, StaLtaDetector,
    ThresholdBasis,
};

const RATE_HZ: f64 = 100.0;

fn fresh() -> Result<StaLtaDetector, Box<dyn Error>> {
    Ok(StaLtaDetector::new(StaLtaConfig::unselected(), RATE_HZ)?)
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
            // Top bits, mapped to [-1, 1).
            // 31 bits, which an f64 mantissa holds exactly, so the mapping
            // is a conversion rather than an approximation.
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

#[test]
fn the_shipped_configuration_says_its_thresholds_were_not_selected() -> Result<(), Box<dyn Error>> {
    // Property: no result computed with these can be reported as tuned. The
    // basis travels on the configuration, and from there onto every candidate.
    let config = StaLtaConfig::unselected();
    assert_eq!(config.thresholds.basis, ThresholdBasis::Unselected);
    assert_eq!(config.thresholds.version, "unselected/1");
    Ok(())
}

#[test]
fn property_1_the_noise_state_updates_only_when_eligibility_permits() -> Result<(), Box<dyn Error>>
{
    let mut detector = fresh()?;
    let samples = noise(4_000);

    // Eligible: the background learns.
    let mut learned = 0_usize;
    for value in &samples {
        if detector
            .observe(*value, Eligibility::Eligible)
            .noise_updated
        {
            learned += 1;
        }
    }
    assert_eq!(
        learned,
        samples.len(),
        "an eligible stream teaches the noise"
    );

    // DetectOnly: usable for detection, never for learning.
    let mut restricted = fresh()?;
    for value in &samples {
        assert!(
            !restricted
                .observe(*value, Eligibility::DetectOnly)
                .noise_updated,
            "a detect-only stream must not teach the noise state"
        );
    }

    // Excluded: nothing happens at all, not even a sample count.
    let mut excluded = fresh()?;
    for value in &samples {
        let step = excluded.observe(*value, Eligibility::Excluded);
        assert!(!step.noise_updated);
        assert!(step.candidate.is_none());
    }
    assert_eq!(
        excluded.samples_seen(),
        0,
        "an excluded sample is not a quiet sample"
    );
    Ok(())
}

#[test]
fn property_1_the_background_is_held_while_triggered() -> Result<(), Box<dyn Error>> {
    // The rule that keeps a detector from learning that an earthquake is the
    // new normal. Without it a long arrival raises the threshold out from under
    // itself and the candidate closes while the ground is still moving.
    let mut detector = fresh()?;
    for value in step_signal(4_000, 2_000, 40.0) {
        let step = detector.observe(value, Eligibility::Eligible);
        if step.phase == Phase::Triggered {
            assert!(
                !step.noise_updated,
                "the background must not learn from the signal it is measuring"
            );
        }
    }
    assert!(
        detector
            .eligibility_reasons()
            .contains(&EligibilityReason::AboveThreshold)
            || detector.phase() != Phase::Triggered
    );
    Ok(())
}

#[test]
fn property_2_bands_thresholds_debounce_and_reset_are_all_exposed() -> Result<(), Box<dyn Error>> {
    // Property: a configuration digest covers everything that could change the
    // answer. If any of these were embedded in the code instead, two runs with
    // the same digest could disagree.
    let config = StaLtaConfig::unselected();
    let rendered = serde_json::to_value(&config).expect("the configuration serializes");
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

    // Reset behaviour is exposed as a reason, not an implicit clearing.
    let mut detector = fresh()?;
    detector.reset(ResetReason::Discontinuity);
    assert_eq!(detector.last_reset(), ResetReason::Discontinuity);
    assert_eq!(detector.phase(), Phase::Warmup);
    assert_eq!(detector.samples_seen(), 0);
    Ok(())
}

#[test]
fn property_3_the_first_crossing_is_retained_and_never_revised() -> Result<(), Box<dyn Error>> {
    // A detector that reported the moment it finished deciding would report a
    // later onset for a stronger signal, which is backwards. The onset is the
    // first crossing, even though the candidate becomes reportable later.
    let mut detector = fresh()?;
    let quiet = 4_000;
    let mut crossing_index = None;
    let mut reported = None;

    for (index, value) in step_signal(quiet, 2_000, 60.0).into_iter().enumerate() {
        let step = detector.observe(value, Eligibility::Eligible);
        if crossing_index.is_none() && step.phase == Phase::Triggered {
            crossing_index = Some(index as u64);
        }
        if let Some(onset) = step.candidate {
            reported = Some((index as u64, onset));
            break;
        }
    }

    let crossing = crossing_index.expect("the signal triggers");
    let (reported_at, onset) = reported.expect("a candidate becomes reportable");
    assert_eq!(
        onset.first_crossing_index, crossing,
        "the onset must be the first crossing"
    );
    assert!(
        reported_at > onset.first_crossing_index,
        "a candidate is confirmed after its onset, not at it"
    );
    assert!(onset.peak_value >= onset.first_crossing_value);
    assert!(onset.first_crossing_value >= onset.threshold);
    Ok(())
}

#[test]
fn property_4_state_and_work_per_sample_are_bounded() -> Result<(), Box<dyn Error>> {
    // The state is a fixed set of scalars. A detector that retained its inputs
    // could not run for a day, and one whose per-sample work grew with history
    // would slow down exactly when a long signal arrived.
    let mut detector = fresh()?;
    let before = std::mem::size_of_val(&detector);
    for value in noise(200_000) {
        detector.observe(value, Eligibility::Eligible);
    }
    assert_eq!(
        std::mem::size_of_val(&detector),
        before,
        "the detector's state grew with the samples it saw"
    );
    assert_eq!(detector.samples_seen(), 200_000);
    Ok(())
}

#[test]
fn property_5_chunking_does_not_change_the_answer() -> Result<(), Box<dyn Error>> {
    // The invariant C0 exists to provide, at this stage: a detector fed one
    // block and the same detector fed the same samples in ragged pieces must
    // reach identical state and identical candidates. Transport packetization
    // is not a scientific input.
    let samples = step_signal(4_000, 4_000, 30.0);

    let mut whole = fresh()?;
    let mut whole_onsets = Vec::new();
    for value in &samples {
        if let Some(onset) = whole.observe(*value, Eligibility::Eligible).candidate {
            whole_onsets.push(onset);
        }
    }

    let mut chunked = fresh()?;
    let mut chunked_onsets = Vec::new();
    // Ragged on purpose, and not a divisor of the length.
    let sizes = [1_usize, 7, 3, 250, 13, 1_000, 61];
    let mut at = 0_usize;
    let mut size_index = 0_usize;
    while at < samples.len() {
        let size = sizes[size_index % sizes.len()].min(samples.len() - at);
        for value in &samples[at..at + size] {
            if let Some(onset) = chunked.observe(*value, Eligibility::Eligible).candidate {
                chunked_onsets.push(onset);
            }
        }
        at += size;
        size_index += 1;
    }

    assert_eq!(
        whole_onsets, chunked_onsets,
        "record boundaries changed the candidates"
    );
    assert_eq!(whole.samples_seen(), chunked.samples_seen());
    assert_eq!(whole.phase(), chunked.phase());
    assert_eq!(
        whole.characteristic_value(),
        chunked.characteristic_value(),
        "record boundaries changed the characteristic value"
    );
    Ok(())
}

#[test]
fn property_6_a_candidate_declares_no_event() -> Result<(), Box<dyn Error>> {
    // Structural, not behavioural: there is no field on the onset a caller
    // could read as an event, a location, or a severity. If one is ever added,
    // this test is where the decision has to be argued.
    let mut detector = fresh()?;
    let mut found = None;
    for value in step_signal(4_000, 2_000, 60.0) {
        if let Some(onset) = detector.observe(value, Eligibility::Eligible).candidate {
            found = Some(onset);
            break;
        }
    }
    let onset = found.expect("the signal triggers");
    let rendered = format!("{onset:?}");
    for forbidden in ["event", "magnitude", "latitude", "longitude", "severity"] {
        assert!(
            !rendered.to_lowercase().contains(forbidden),
            "a candidate carries {forbidden}, which is not a candidate's to carry"
        );
    }
    Ok(())
}

#[test]
fn quiet_noise_alone_does_not_trigger() -> Result<(), Box<dyn Error>> {
    // Not a false-alarm rate: this is stationary synthetic noise with no
    // outliers, and a detector that fired on it would be broken rather than
    // badly tuned. The real rate is a property of real noise and is not
    // measurable here.
    let mut detector = fresh()?;
    let mut candidates = 0_usize;
    for value in noise(60_000) {
        if detector
            .observe(value, Eligibility::Eligible)
            .candidate
            .is_some()
        {
            candidates += 1;
        }
    }
    assert_eq!(candidates, 0, "stationary synthetic noise triggered");
    Ok(())
}

#[test]
fn a_reset_discards_the_background_rather_than_carrying_it_across_a_gap()
-> Result<(), Box<dyn Error>> {
    // Carrying a quiet background across a gap would measure a new signal
    // against an old quiet, and the first samples after the gap would look
    // enormous.
    let mut detector = fresh()?;
    for value in noise(4_000) {
        detector.observe(value, Eligibility::Eligible);
    }
    assert_eq!(detector.phase(), Phase::Quiet);

    detector.reset(ResetReason::Discontinuity);
    assert_eq!(detector.phase(), Phase::Warmup);
    assert!(detector.characteristic_value().is_none());
    // And it will not decide anything until it has learned a background again.
    let mut candidates = 0_usize;
    for value in noise(100) {
        if detector
            .observe(value, Eligibility::Eligible)
            .candidate
            .is_some()
        {
            candidates += 1;
        }
    }
    assert_eq!(candidates, 0, "a reset detector decided before warming up");
    Ok(())
}

#[test]
fn warmup_is_reported_as_a_reason_with_the_samples_still_needed() -> Result<(), Box<dyn Error>> {
    let mut detector = fresh()?;
    for value in noise(100) {
        detector.observe(value, Eligibility::Eligible);
    }
    let reasons = detector.eligibility_reasons();
    let remaining = reasons.iter().find_map(|reason| match reason {
        EligibilityReason::NoiseWarmup { samples_remaining } => Some(*samples_remaining),
        _ => None,
    });
    assert_eq!(
        remaining,
        Some(900),
        "warmup must say how much longer, not merely that it is warming"
    );
    Ok(())
}

#[test]
fn a_configuration_that_could_not_detect_is_refused_rather_than_run() -> Result<(), Box<dyn Error>>
{
    let mut config = StaLtaConfig::unselected();

    // A long window no longer than the short one measures the signal against
    // itself and the ratio never leaves one.
    config.windows.long_seconds = config.windows.short_seconds;
    assert!(StaLtaDetector::new(config.clone(), RATE_HZ).is_err());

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
    Ok(())
}

#[test]
fn debounce_prevents_one_arrival_from_becoming_many_candidates() -> Result<(), Box<dyn Error>> {
    // A signal that crosses, falls back, and crosses again within the debounce
    // is one detection. Reporting it three times would look like three
    // arrivals to anything downstream.
    let mut config = StaLtaConfig::unselected();
    config.thresholds.debounce_seconds = 5.0;
    let mut detector = StaLtaDetector::new(config, RATE_HZ).expect("valid");

    // Quiet, then three separated bursts. The separations are 0.5 s, well
    // inside the 5 s debounce, so all three are one detection. Written with
    // real quiet between them: contiguous bursts would be one long signal and
    // would not exercise the debounce at all.
    let mut samples = noise(4_000);
    for _ in 0..3 {
        samples.extend(noise(200).iter().map(|value| value * 60.0));
        samples.extend(noise(50));
    }
    let mut candidates = 0_usize;
    for value in samples {
        if detector
            .observe(value, Eligibility::Eligible)
            .candidate
            .is_some()
        {
            candidates += 1;
        }
    }
    assert_eq!(
        candidates, 1,
        "one arrival within the debounce produced {candidates} candidates"
    );
    Ok(())
}
