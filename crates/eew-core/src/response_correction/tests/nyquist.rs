//! The new initializer must agree in phase as well as amplitude: dropping its
//! origin pole would introduce a one-sample advance.
use super::*;

const REFERENCE: &str =
    include_str!("../../../../../tests/fixtures/scipy-response-correction/v3/reference.json");

pub(in crate::response_correction) fn document(reverse: bool) -> Result<String, Box<dyn Error>> {
    let reference: BoundedReferenceCorpus = serde_json::from_str(REFERENCE)?;
    let mut roots = Vec::new();
    for (name, values) in [
        ("Zero", &reference.configuration.sensor_zeros),
        ("Pole", &reference.configuration.sensor_poles),
    ] {
        for (index, [real, imaginary]) in values.iter().enumerate() {
            roots.push(format!(
                "<{name} number=\"{index}\"><Real>{real}</Real><Imaginary>{imaginary}</Imaginary></{name}>"
            ));
        }
    }
    if reverse {
        roots.reverse();
    }
    let mut source = bounded_full_response_stationxml();
    let first = source
        .find("<Zero number=\"0\">")
        .ok_or("missing fixture zeros")?;
    let end = source[first..]
        .find("</PolesZeros>")
        .ok_or("missing fixture PZ end")?
        + first;
    source.replace_range(first..end, &roots.concat());
    Ok(source)
}

pub(super) fn design(
    source: &str,
    profile: ResponseCorrectionProfile,
) -> Result<CausalResponseCorrectionDesign, ResponseCorrectionUnavailableReason> {
    let snapshot = admitted_response(source).expect("authored StationXML admission");
    CausalResponseCorrectionDesign::for_response_with_profile(
        test_config().expect("authored configuration"),
        100.0,
        1.0,
        snapshot.catalog().epochs()[0]
            .instrument_response()
            .expect("fixture response"),
        profile,
    )
}

pub(super) fn bounded(
    design: &CausalResponseCorrectionDesign,
) -> Result<&BoundedFullResponseCorrectionDesign, Box<dyn Error>> {
    let ResponseCorrectionImplementation::BoundedFull { design } = &design.implementation else {
        return Err("expected bounded correction".into());
    };
    Ok(design)
}

#[test]
fn degree_five_matches_scipy_qr_svd_phase_and_streaming() -> Result<(), Box<dyn Error>> {
    #[derive(Deserialize)]
    struct SolverReference {
        independent_solver_check: SolverCheck,
    }
    #[derive(Deserialize)]
    struct SolverCheck {
        absolute_coefficient_tolerance: f64,
        augmented_qr_coefficients: Vec<f64>,
        augmented_svd_coefficients: Vec<f64>,
    }
    let reference: BoundedReferenceCorpus = serde_json::from_str(REFERENCE)?;
    let solver: SolverReference = serde_json::from_str(REFERENCE)?;
    assert_eq!(
        reference.schema,
        "eew.scipy-bounded-full-response-reference/3"
    );
    assert_eq!(reference.reference.scipy_version, "1.18.0");
    assert_eq!(reference.reference.numpy_version, "2.5.2");
    assert_eq!(
        solver
            .independent_solver_check
            .absolute_coefficient_tolerance,
        1e-8
    );
    let actual = design(
        &document(false)?,
        ResponseCorrectionProfile::NyquistRegularizedV6,
    )
    .map_err(|e| format!("regularized design rejected: {e:?}"))?;
    let full = bounded(&actual)?;
    assert_eq!(
        full.identity,
        crate::BOUNDED_FULL_RESPONSE_NYQUIST_REGULARIZED_IDENTITY
    );
    assert_eq!(
        full.sos_sections.len(),
        crate::FULL_RESPONSE_NYQUIST_REGULARIZED_MAX_SOS
    );
    assert_eq!(crate::FULL_RESPONSE_MAX_SOS, 5);
    assert_eq!(
        full.target_identity,
        "digital-butterworth-highpass4+lowpass4/1"
    );
    assert_eq!(
        (
            full.target_high_pass_order,
            full.target_low_pass_order,
            full.target_delay_samples
        ),
        (4, 4, 7)
    );
    for (observed, expected) in [
        (&full.analog_zeros, &reference.configuration.sensor_zeros),
        (&full.analog_poles, &reference.configuration.sensor_poles),
    ] {
        let mut expected = expected.clone();
        expected.sort_by(|left, right| {
            left[0]
                .total_cmp(&right[0])
                .then_with(|| left[1].total_cmp(&right[1]))
        });
        assert_eq!(observed.len(), expected.len());
        for (observed, [real, imaginary]) in observed.iter().zip(expected) {
            assert_eq!((observed.real, observed.imaginary), (real, imaginary));
        }
    }
    assert_eq!(full.selected_tap_count, reference.selection.tap_count);
    assert_eq!(
        full.selected_ridge_exponent,
        reference.selection.ridge_exponent
    );
    for expected in [
        &reference.selection.residual_fir_taps,
        &solver.independent_solver_check.augmented_qr_coefficients,
        &solver.independent_solver_check.augmented_svd_coefficients,
    ] {
        assert_eq!(full.residual_fir_taps.len(), expected.len());
        for (actual, expected) in full.residual_fir_taps.iter().zip(expected) {
            assert_close(*actual, *expected, 1e-8);
        }
    }
    for expected in &reference.correction_frequency_response {
        let response = actual.response_at(expected.frequency_hz)?;
        assert_close(response.magnitude, expected.magnitude, 1e-7);
        let phase = response.phase_radians - expected.phase_radians;
        assert_close(phase.sin().atan2(phase.cos()), 0.0, 1e-7);
    }
    let validation = &full.validation;
    let fine = &reference.validation.fine;
    for (actual, expected) in [
        (
            validation.maximum_magnitude_error,
            fine.maximum_magnitude_error,
        ),
        (validation.rms_magnitude_error, fine.rms_magnitude_error),
        (validation.mean_delay_seconds, fine.mean_delay_seconds),
        (validation.delay_spread_seconds, fine.delay_spread_seconds),
        (
            validation.residual_fir_maximum_gain,
            fine.residual_fir_maximum_gain,
        ),
        (
            validation.residual_fir_l1_norm,
            reference.validation.residual_fir_l1_norm,
        ),
    ] {
        assert_close(actual, expected, 2e-8);
    }
    assert!(
        validation.transient_tail_mass_fraction <= crate::FULL_RESPONSE_MAX_TRANSIENT_TAIL_FRACTION
    );
    assert!(
        validation.transient_guard_mass_fraction
            <= crate::FULL_RESPONSE_MAX_TRANSIENT_GUARD_FRACTION
    );
    let sections = actual.implementation.sections();
    let mut states = vec![SectionState::default(); sections.len()];
    let mut fir = FirState::new(actual.residual_fir_tap_count);
    let mut output = Vec::new();
    for (chunk, expected) in [
        (
            &reference.input[..reference.split.index],
            &reference.split.first_output,
        ),
        (
            &reference.input[reference.split.index..],
            &reference.split.second_output,
        ),
    ] {
        assert_eq!(chunk.len(), expected.len());
        for (input, expected) in chunk.iter().zip(expected) {
            let mut value = *input;
            for (section, state) in sections.iter().copied().zip(&mut states) {
                value = state.run(section, value);
            }
            value = fir.run(actual.implementation.residual_fir_taps(), value);
            assert_close(value, *expected, 2e-8);
            output.push(value);
        }
    }
    assert_eq!(output, process_reference(&actual, &reference.input));
    assert_eq!(output.len(), reference.output.len());
    for (actual, expected) in output.iter().zip(reference.output) {
        assert_close(*actual, expected, 2e-8);
    }
    let reordered = design(
        &document(true)?,
        ResponseCorrectionProfile::NyquistRegularizedV6,
    )
    .map_err(|e| format!("permuted design rejected: {e:?}"))?;
    assert_eq!(full, bounded(&reordered)?);
    Ok(())
}

#[test]
fn degree_five_streams_reuses_design_and_resets_sample_state() -> Result<(), Box<dyn Error>> {
    full_response_streaming_check(
        &document(false)?,
        ResponseCorrectionProfile::NyquistRegularizedV6,
    )
}

#[test]
fn degree_five_remains_unsupported_by_every_previous_generation() -> Result<(), Box<dyn Error>> {
    let source = document(false)?;
    for profile in [
        ResponseCorrectionProfile::LegacyV3,
        ResponseCorrectionProfile::CompleteAnchorV4,
        ResponseCorrectionProfile::CompensatedAnchorV5,
    ] {
        assert!(matches!(
            design(&source, profile),
            Err(
                ResponseCorrectionUnavailableReason::UnsupportedRootCardinality {
                    stage_number: 1,
                    zero_count: 6,
                    pole_count: 11
                }
            )
        ));
    }
    Ok(())
}

#[test]
fn regularized_shape_and_nonconjugate_roots_fail_closed() -> Result<(), Box<dyn Error>> {
    let source = document(false)?;
    let wrong = source.replace("<Real>-8</Real>", "<Real>0</Real>");
    assert!(matches!(
        design(&wrong, ResponseCorrectionProfile::NyquistRegularizedV6),
        Err(
            ResponseCorrectionUnavailableReason::BoundedFullResponseRejected {
                detail: BoundedResponseCorrectionRejection::UnsupportedRegularizedRootShape {
                    origin_zero_count: 3,
                    ..
                }
            }
        )
    ));
    let wrong = source.replace("<Imaginary>90</Imaginary>", "<Imaginary>91</Imaginary>");
    assert!(matches!(
        design(&wrong, ResponseCorrectionProfile::NyquistRegularizedV6),
        Err(
            ResponseCorrectionUnavailableReason::BoundedFullResponseRejected {
                detail: BoundedResponseCorrectionRejection::NonConjugateRoots {
                    kind: crate::ResponseRootKind::Pole
                }
            }
        )
    ));
    Ok(())
}

#[test]
fn regularized_profile_does_not_relabel_previous_families() -> Result<(), Box<dyn Error>> {
    for (_, source, _, _) in bounded_root_family_stationxmls() {
        assert!(matches!(
            design(&source, ResponseCorrectionProfile::NyquistRegularizedV6),
            Err(ResponseCorrectionUnavailableReason::UnsupportedRootCardinality { .. })
        ));
    }
    Ok(())
}

#[test]
fn regularized_profile_refuses_both_narrow_two_zero_two_pole_shapes() -> Result<(), Box<dyn Error>>
{
    let mut reference: ReferenceCorpus = serde_json::from_str(SCIPY_REFERENCE)?;
    assert_eq!(reference.configuration.sensor_zeros, [[0.0, 0.0]; 2]);
    assert_eq!(reference.configuration.sensor_poles.len(), 2);
    for first_zero_real in [0.0, -0.02] {
        reference.configuration.sensor_zeros[0][0] = first_zero_real;
        let source = supported_stationxml(&reference.configuration);
        assert!(matches!(
            design(&source, ResponseCorrectionProfile::NyquistRegularizedV6),
            Err(
                ResponseCorrectionUnavailableReason::UnsupportedRootCardinality {
                    stage_number: 1,
                    zero_count: 2,
                    pole_count: 2,
                }
            )
        ));
    }
    Ok(())
}

#[test]
fn this_mixed_origin_fixture_is_refused_by_the_prior_profile() -> Result<(), Box<dyn Error>> {
    let source = bounded_full_response_stationxml().replace(
        "<Zero number=\"2\"><Real>-0.02</Real><Imaginary>0</Imaginary></Zero>",
        "<Zero number=\"2\"><Real>0</Real><Imaginary>0</Imaginary></Zero>",
    );
    let snapshot = admitted_response(&source)?;
    let stage = &snapshot.catalog().epochs()[0]
        .instrument_response()
        .ok_or("fixture response")?
        .stages()[0];
    let AdmittedResponseTransferFunction::PolesZeros { zeros, poles, .. } =
        stage.transfer_function()
    else {
        return Err("fixture pole-zero stage".into());
    };
    assert_eq!((zeros.len(), poles.len()), (4, 6));
    assert_eq!(
        zeros
            .iter()
            .filter(|z| z.real() == 0.0 && z.imaginary() == 0.0)
            .count(),
        3
    );
    // This exact authored value is refused. The floating-point Jury check is
    // not a structural proof that every possible mixed-origin pair is refused.
    let refusal = design(&source, ResponseCorrectionProfile::CompensatedAnchorV5);
    assert!(
        matches!(
            refusal,
            Err(
                ResponseCorrectionUnavailableReason::BoundedFullResponseRejected {
                    detail: BoundedResponseCorrectionRejection::UnstableDerivedSection,
                }
            )
        ),
        "unexpected fixture result: {refusal:?}"
    );
    Ok(())
}
