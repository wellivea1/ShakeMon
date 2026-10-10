use super::{CanonicalZneVector, WOOD_ANDERSON_HISTORY, coefficient_hash, coefficients, convert};
use serde_json::Value;
use std::{collections::VecDeque, error::Error};

fn value(bits: &Value) -> Result<f64, Box<dyn Error>> {
    Ok(f64::from_bits(u64::from_str_radix(
        bits.as_str().ok_or("bits")?,
        16,
    )?))
}

#[test]
fn wood_anderson_matches_independent_finite_history_reference() -> Result<(), Box<dyn Error>> {
    let reference: Value = serde_json::from_slice(include_bytes!(
        "../../tests/fixtures/wood-anderson-reference.json"
    ))?;
    for (name, kernel) in [
        ("velocity", &coefficients::VELOCITY),
        ("acceleration", &coefficients::ACCELERATION),
    ] {
        assert_eq!(
            coefficient_hash(kernel).to_hex(),
            reference["kernels"][name]["sha256"]
                .as_str()
                .ok_or("digest")?
        );
        let mut history = VecDeque::new();
        let expected = reference[format!("{name}_output")]
            .as_array()
            .ok_or("outputs")?;
        for (i, bits) in reference["input"]
            .as_array()
            .ok_or("input")?
            .iter()
            .enumerate()
        {
            let x = value(bits)?;
            let y = convert(
                &mut history,
                CanonicalZneVector {
                    z_up: 0.0,
                    north: x,
                    east: -2.0 * x,
                },
                kernel,
            )?;
            if i + 1 < WOOD_ANDERSON_HISTORY {
                assert!(y.is_none());
            } else {
                let y = y.ok_or("warmup did not finish")?;
                let expected = value(&expected[i + 1 - WOOD_ANDERSON_HISTORY])?;
                assert!((y.north - expected).abs() <= 2e-12 * (1.0 + expected.abs()));
                assert_eq!(y.east, -2.0 * y.north);
                assert_eq!(y.z_up, 0.0);
            }
            assert!(history.len() <= WOOD_ANDERSON_HISTORY);
        }
    }
    Ok(())
}

#[test]
fn wood_anderson_transfer_matches_declared_bilinear_response() {
    let w0 = std::f64::consts::TAU / 0.8;
    for (velocity, kernel) in [
        (true, &coefficients::VELOCITY),
        (false, &coefficients::ACCELERATION),
    ] {
        for i in 0_u32..=1024 {
            let f = 0.5 + 19.5 * f64::from(i) / 1024.0;
            let theta = std::f64::consts::TAU * f / 50.0;
            let w = 100.0 * (theta / 2.0).tan();
            let d_re = w0 * w0 - w * w;
            let d_im = 1.4 * w0 * w;
            let d2 = d_re * d_re + d_im * d_im;
            let (expected_re, expected_im) = if velocity {
                (2080.0 * w * d_im / d2, 2080.0 * w * d_re / d2)
            } else {
                (2080.0 * d_re / d2, -2080.0 * d_im / d2)
            };
            let mut re = 0.0;
            let mut im = 0.0;
            for (lag, c) in kernel.iter().enumerate() {
                let phase = theta * f64::from(u32::try_from(lag).expect("201 taps"));
                re += c * phase.cos();
                im -= c * phase.sin();
            }
            // Finite-truncation/discretization conformance, not amplitude qualification.
            assert!((re - expected_re).hypot(im - expected_im) < 1e-6);
        }
    }
}
