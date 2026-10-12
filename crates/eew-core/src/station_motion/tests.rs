use std::{collections::VecDeque, error::Error};

use serde_json::Value;

use super::{CanonicalZneVector, MotionPeaks, coefficient_hash, coefficients, convert};
use super::{MotionReset, Stream, continuity};

#[test]
fn later_natural_window_with_two_microsecond_overlap_resets_without_changing_utc()
-> Result<(), Box<dyn Error>> {
    let previous = Stream {
        basis: Vec::new(),
        end: eew_domain::UtcTimestamp::from_unix_nanos(1_489_511_412_008_396_000)?,
        window_index: 1_489_511_411,
        history: VecDeque::new(),
    };
    let observed = eew_domain::UtcTimestamp::from_unix_nanos(1_489_511_412_008_394_000)?;
    assert_eq!(
        continuity(&previous, &[], observed, 1_489_511_412)?,
        Some(MotionReset::Overlap)
    );
    assert_eq!(observed.unix_nanos(), 1_489_511_412_008_394_000);
    assert!(continuity(&previous, &[], observed, 1_489_511_411).is_err());
    Ok(())
}

fn decode(bits: &Value) -> Result<f64, Box<dyn Error>> {
    Ok(f64::from_bits(u64::from_str_radix(
        bits.as_str().ok_or("bits string")?,
        16,
    )?))
}

fn vector(bits: &Value) -> Result<CanonicalZneVector, Box<dyn Error>> {
    Ok(CanonicalZneVector {
        z_up: decode(&bits[0])?,
        north: decode(&bits[1])?,
        east: decode(&bits[2])?,
    })
}

#[test]
fn fixed_conversions_match_independent_lfilter_bits_and_full_history() -> Result<(), Box<dyn Error>>
{
    let reference: Value = serde_json::from_str(include_str!(
        "../../tests/fixtures/station-motion-conversion-reference.json"
    ))?;
    for (name, kernel) in [
        ("differentiate", coefficients::DIFFERENTIATE.as_slice()),
        ("integrate", coefficients::INTEGRATE.as_slice()),
    ] {
        let expected = &reference["kernels"][name];
        assert_eq!(
            coefficient_hash(kernel).to_hex(),
            expected["coefficient_bits_le_sha256"]
                .as_str()
                .ok_or("hash")?
        );
        for (index, bit) in expected["coefficient_bits"]
            .as_array()
            .ok_or("coefficients")?
            .iter()
            .enumerate()
        {
            assert_eq!(kernel[index].to_bits(), decode(bit)?.to_bits());
        }
        let mut history = VecDeque::new();
        let mut outputs = Vec::new();
        for (index, bits) in reference["input_vector_bits"]
            .as_array()
            .ok_or("inputs")?
            .iter()
            .enumerate()
        {
            let output = convert(&mut history, vector(bits)?, kernel)?;
            assert_eq!(output.is_some(), index + 1 >= kernel.len());
            assert!(history.len() <= kernel.len());
            outputs.push(output);
        }
        for (position, bits) in expected["sample_positions"]
            .as_array()
            .ok_or("positions")?
            .iter()
            .zip(
                expected["expected_vector_bits"]
                    .as_array()
                    .ok_or("expected outputs")?,
            )
        {
            let position = usize::try_from(position.as_u64().ok_or("position")?)?;
            if let Some(actual) = outputs[position] {
                let expected = vector(bits)?;
                for (a, b) in [
                    (actual.z_up, expected.z_up),
                    (actual.north, expected.north),
                    (actual.east, expected.east),
                ] {
                    assert!(
                        (a - b).abs() <= 2e-12 * (1.0 + b.abs()),
                        "{name}: {a} != {b}"
                    );
                }
            }
        }
    }
    Ok(())
}

#[test]
fn conversion_transfer_phase_dc_and_outside_band_are_bounded() {
    for (integrate, kernel) in [
        (false, coefficients::DIFFERENTIATE.as_slice()),
        (true, coefficients::INTEGRATE.as_slice()),
    ] {
        let half = (kernel.len() - 1) / 2;
        assert_eq!(kernel[half], 0.0);
        for index in 0..half {
            assert_eq!(
                kernel[index].to_bits(),
                (-kernel[kernel.len() - 1 - index]).to_bits()
            );
        }
        for point in 0_u32..=4096 {
            let frequency = 0.5 + 19.5 * f64::from(point) / 4096.0;
            let omega = std::f64::consts::TAU * frequency / 50.0;
            let mut response = 0.0;
            for offset in 1..=half {
                let offset_f64 =
                    f64::from(u32::try_from(offset).expect("bounded coefficient index"));
                response += 2.0 * kernel[half - offset] * (omega * offset_f64).sin();
            }
            let desired = if integrate {
                -1.0 / (std::f64::consts::TAU * frequency)
            } else {
                std::f64::consts::TAU * frequency
            };
            // Engineering design criterion, not regional/broadband accuracy.
            assert!((response / desired - 1.0).abs() < 0.01);
        }
        for point in 0_u32..=4096 {
            let omega = std::f64::consts::PI * f64::from(point) / 4096.0;
            let response: f64 = (1..=half)
                .map(|offset| {
                    let offset_f64 =
                        f64::from(u32::try_from(offset).expect("bounded coefficient index"));
                    2.0 * kernel[half - offset] * (omega * offset_f64).sin()
                })
                .sum();
            assert!(response.abs() <= if integrate { 0.4 } else { 160.0 });
        }
    }
}

#[test]
fn vector_peaks_use_simultaneous_norms_preserve_zero_and_scale() -> Result<(), Box<dyn Error>> {
    let mut peaks = MotionPeaks::default();
    peaks.observe(CanonicalZneVector {
        z_up: 0.0,
        north: 0.0,
        east: 0.0,
    })?;
    assert_eq!(peaks, MotionPeaks::default());
    peaks.observe(CanonicalZneVector {
        z_up: -2.0,
        north: 3.0,
        east: 4.0,
    })?;
    peaks.observe(CanonicalZneVector {
        z_up: 4.0,
        north: 0.0,
        east: 0.0,
    })?;
    assert_eq!(peaks.horizontal_vector, 5.0);
    assert_eq!(peaks.three_component_vector, 29_f64.sqrt());
    assert_ne!(peaks.three_component_vector, 41_f64.sqrt());
    Ok(())
}

#[test]
fn converter_reset_prefix_and_sign_scaling_are_exact() -> Result<(), Box<dyn Error>> {
    let kernel = coefficients::INTEGRATE.as_slice();
    let mut first = VecDeque::new();
    let mut scaled = VecDeque::new();
    for index in 0_u32..900 {
        let value = (f64::from(index) * 0.1).sin();
        let one = CanonicalZneVector {
            z_up: value,
            north: value * 2.0,
            east: 0.0,
        };
        let two = CanonicalZneVector {
            z_up: -one.z_up * 2.0,
            north: -one.north * 2.0,
            east: 0.0,
        };
        let a = convert(&mut first, one, kernel)?;
        let b = convert(&mut scaled, two, kernel)?;
        if let (Some(a), Some(b)) = (a, b) {
            assert_eq!(a.z_up * -2.0, b.z_up);
            assert_eq!(a.north * -2.0, b.north);
        }
    }
    first.clear();
    let mut fresh = VecDeque::new();
    for _index in 0..600 {
        let value = CanonicalZneVector {
            z_up: 0.2,
            north: -0.4,
            east: 0.0,
        };
        assert_eq!(
            convert(&mut first, value, kernel)?,
            convert(&mut fresh, value, kernel)?
        );
    }
    Ok(())
}
