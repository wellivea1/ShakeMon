//! Generation /7 searches the registered equalization delays smallest first.
//! A longer causal digital filter needs more delay before the residual FIR can
//! equalize it; the accuracy, gain, L1 and transient limits do not change.
//! The authored 4/6 family needs five samples more than its added filter delay.
use super::nyquist::{bounded, design};
use super::*;
use crate::bounded_response_equalizer::FULL_RESPONSE_DELAY_SEARCH_SAMPLES;
use crate::{
    FULL_RESPONSE_MAX_DELAY_ERROR_SECONDS, FULL_RESPONSE_MAX_DELAY_SPREAD_SECONDS,
    FULL_RESPONSE_MAX_FIR_GAIN, FULL_RESPONSE_MAX_FIR_L1, FULL_RESPONSE_MAX_MAGNITUDE_ERROR,
    FULL_RESPONSE_RMS_MAGNITUDE_ERROR,
};

const FIR: [&str; 9] = [
    "0.02", "-0.03", "0.05", "0.78", "0.25", "-0.10", "0.04", "-0.02", "0.01",
];

/// Delays the authored digital filter by `shift` samples by prepending zero
/// taps. The declared stage delay and correction are unchanged.
pub(in crate::response_correction) fn shifted(source: &str, shift: usize) -> String {
    let start = source
        .find("<NumeratorCoefficient i=\"0\">")
        .expect("authored FIR");
    let end = source
        .rfind("</NumeratorCoefficient>")
        .expect("authored FIR end")
        + "</NumeratorCoefficient>".len();
    let taps = std::iter::repeat_n("0", shift)
        .chain(FIR)
        .enumerate()
        .map(|(index, value)| {
            format!("<NumeratorCoefficient i=\"{index}\">{value}</NumeratorCoefficient>")
        })
        .collect::<String>();
    let mut document = source.to_owned();
    document.replace_range(start..end, &taps);
    document
}

fn family(name: &str) -> String {
    bounded_root_family_stationxmls()
        .into_iter()
        .find(|(family, ..)| *family == name)
        .map(|(_, source, ..)| source)
        .expect("authored root family")
}

fn refused_without_candidate(
    result: Result<CausalResponseCorrectionDesign, ResponseCorrectionUnavailableReason>,
) {
    assert!(
        matches!(
            result,
            Err(
                ResponseCorrectionUnavailableReason::BoundedFullResponseRejected {
                    detail: BoundedResponseCorrectionRejection::NoRegisteredCandidate,
                }
            )
        ),
        "expected no registered candidate, got {result:?}"
    );
}

fn assert_within_frozen_limits(full: &BoundedFullResponseCorrectionDesign) {
    let validation = &full.validation;
    let resolution = &validation.resolution;
    assert!(
        validation.maximum_magnitude_error + resolution.maximum_magnitude_error_delta
            <= FULL_RESPONSE_MAX_MAGNITUDE_ERROR
    );
    assert!(
        validation.rms_magnitude_error + resolution.rms_magnitude_error_delta
            <= FULL_RESPONSE_RMS_MAGNITUDE_ERROR
    );
    assert!(
        validation.mean_delay_error_seconds + resolution.mean_delay_seconds_delta
            <= FULL_RESPONSE_MAX_DELAY_ERROR_SECONDS
    );
    assert!(
        validation.delay_spread_seconds + resolution.delay_spread_seconds_delta
            <= FULL_RESPONSE_MAX_DELAY_SPREAD_SECONDS
    );
    assert!(validation.residual_fir_maximum_gain <= FULL_RESPONSE_MAX_FIR_GAIN);
    assert!(validation.residual_fir_l1_norm <= FULL_RESPONSE_MAX_FIR_L1);
}

#[test]
fn delay_search_keeps_the_fixed_delay_design_when_it_already_passes() -> Result<(), Box<dyn Error>>
{
    let mut sources = bounded_root_family_stationxmls()
        .into_iter()
        .map(|(name, source, ..)| (name, source))
        .collect::<Vec<_>>();
    sources.push(("2/5", odd_full_response_stationxml()));
    for (name, source) in sources {
        let fixed = design(&source, ResponseCorrectionProfile::CompensatedAnchorV5)
            .map_err(|error| format!("{name}: {error:?}"))?;
        let searched = design(&source, ResponseCorrectionProfile::CompensatedDelaySearchV7)
            .map_err(|error| format!("{name}: {error:?}"))?;
        let (fixed_full, searched_full) = (bounded(&fixed)?, bounded(&searched)?);
        assert_eq!(searched_full.target_delay_samples, 7, "{name}");
        assert_eq!(
            searched_full.identity,
            crate::BOUNDED_FULL_RESPONSE_DELAY_SEARCH_IDENTITY
        );
        assert_eq!(
            searched_full.sos_sections, fixed_full.sos_sections,
            "{name}"
        );
        assert_eq!(
            searched_full.residual_fir_taps, fixed_full.residual_fir_taps,
            "{name}"
        );
        assert_eq!(
            searched_full.coefficient_sha256, fixed_full.coefficient_sha256,
            "{name}"
        );
        assert_eq!(
            searched.known_residual_delay_seconds.to_bits(),
            fixed.known_residual_delay_seconds.to_bits(),
            "{name}"
        );
        assert_eq!(
            searched.minimum_startup_samples,
            fixed.minimum_startup_samples
        );
    }
    Ok(())
}

#[test]
fn longer_digital_filter_is_recovered_at_the_smallest_passing_delay() -> Result<(), Box<dyn Error>>
{
    // The 32-sample case stands in for a linear-phase datalogger filter.
    for (name, shift, expected) in [("4/6", 3, 8), ("0/4", 4, 10), ("4/6", 32, 37)] {
        let source = shifted(&family(name), shift);
        refused_without_candidate(design(
            &source,
            ResponseCorrectionProfile::CompensatedAnchorV5,
        ));
        let searched = design(&source, ResponseCorrectionProfile::CompensatedDelaySearchV7)
            .map_err(|error| format!("{name} shift {shift}: {error:?}"))?;
        let full = bounded(&searched)?;
        assert_eq!(full.target_delay_samples, expected, "{name} shift {shift}");
        let delay = f64::from(u32::try_from(expected)?) / 100.0;
        assert_eq!(full.equalization_delay_seconds.to_bits(), delay.to_bits());
        assert_eq!(
            full.validation.target_delay_seconds.to_bits(),
            delay.to_bits()
        );
        // The declared stage correction (0.02 s) is already applied upstream.
        assert!((searched.known_residual_delay_seconds - (delay - 0.02)).abs() < 1.0e-15);
        assert_within_frozen_limits(full);
    }
    Ok(())
}

#[test]
fn delay_search_refuses_a_filter_beyond_the_registered_ceiling() {
    assert_eq!(*FULL_RESPONSE_DELAY_SEARCH_SAMPLES.end(), 50);
    // Needs 51 samples, one past the ceiling.
    let source = shifted(&family("4/6"), 46);
    refused_without_candidate(design(
        &source,
        ResponseCorrectionProfile::CompensatedDelaySearchV7,
    ));
}

#[test]
fn delay_search_is_a_distinct_versioned_generation() {
    let profile = ResponseCorrectionProfile::CompensatedDelaySearchV7;
    assert_eq!(
        profile.identity(),
        "eew-core/causal-sensitivity-anchored-pz-correction/7"
    );
    assert_eq!(
        profile.channel_schema(),
        "eew.causal-response-correction-channel.summary/8"
    );
    assert_eq!(
        profile.window_schema(),
        "eew.causal-response-correction-component-window.summary/8"
    );
    assert!(!profile.is_legacy());
    assert_eq!(
        serde_json::to_value(profile).expect("profile serializes"),
        "compensated_delay_search_v7"
    );
}
