//! Intensity estimates.
//!
//! MMI and JMA instrumental intensity are different scales produced by
//! different methods on different data. They are kept in separate types, and
//! the only way to hold "an intensity" generically is [`IntensityEstimate`],
//! which forces a caller to name which scale it has.
//!
//! Nothing here is a calibrated regional ground-motion model. These are
//! published conversion relations applied to whatever amplitude a caller
//! supplies.

use serde::{Deserialize, Serialize};

use crate::ProductError;

/// Which physical measure an MMI value was converted from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MmiBasis {
    /// Converted from peak ground acceleration.
    Pga,
    /// Converted from peak ground velocity.
    Pgv,
}

impl MmiBasis {
    /// Stable label used in serialized products.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Pga => "pga",
            Self::Pgv => "pgv",
        }
    }
}

/// Worden et al. (2012) reverse California coefficients for PGA in cm/s^2.
///
/// The relation is piecewise linear in log10 amplitude about a breakpoint:
/// `c1 + c2*log10(y)` below it and `c3 + c4*log10(y)` above.
const WORDEN_PGA: [f64; 6] = [1.78, 1.55, -1.60, 3.70, 1.57, 0.66];
/// Worden et al. (2012) reverse California coefficients for PGV in cm/s.
const WORDEN_PGV: [f64; 6] = [3.78, 1.47, 2.89, 3.16, 0.53, 0.63];

/// Existing bilinear conversion without source magnitude/distance residuals.
pub const WORDEN_BILINEAR_ID: &str = "worden2012-california-bilinear-no-residuals/1";
pub const WORDEN_BILINEAR_COEFFICIENT_BITS_SHA256: &str =
    "b9b8c6cc62f4a8833536d5cb7928b40912c747aee801d5eda04a27cf7b4f4ebc";

/// Ordered PGA then PGV coefficients, including the published conversion scatter.
/// Producers can bind the actual interpreted coefficient bits in provenance.
#[must_use]
pub const fn worden_bilinear_coefficients() -> [[f64; 6]; 2] {
    [WORDEN_PGA, WORDEN_PGV]
}

/// Lowest MMI the conversion reports.
pub const MMI_MINIMUM: f64 = 1.0;
/// Highest MMI the conversion reports.
pub const MMI_MAXIMUM: f64 = 10.0;

/// An MMI value with its basis, conversion model, and uncertainty.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MmiEstimate {
    /// MMI value, clipped to `[1, 10]`.
    pub value: f64,
    /// Physical measure the value was converted from.
    pub basis: MmiBasis,
    /// Published conversion sigma.
    pub sigma: f64,
    /// Identity of the conversion relation.
    pub conversion_model: String,
    /// Whether clipping altered the value.
    pub clipped: bool,
}

fn worden(amplitude: f64, coefficients: [f64; 6]) -> Result<(f64, bool), ProductError> {
    if !amplitude.is_finite() || amplitude <= 0.0 {
        return Err(ProductError::invalid(
            "amplitude",
            "must be positive and finite to convert to intensity",
        ));
    }
    let [c1, c2, c3, c4, breakpoint_log10, _sigma] = coefficients;
    let log_amplitude = amplitude.log10();
    let raw = if log_amplitude <= breakpoint_log10 {
        c1 + c2 * log_amplitude
    } else {
        c3 + c4 * log_amplitude
    };
    let clamped = raw.clamp(MMI_MINIMUM, MMI_MAXIMUM);
    Ok((clamped, (clamped - raw).abs() > f64::EPSILON))
}

/// Worden et al. (2012) MMI from PGA in cm/s^2.
pub fn mmi_from_pga(pga_cm_s2: f64) -> Result<MmiEstimate, ProductError> {
    let (value, clipped) = worden(pga_cm_s2, WORDEN_PGA)?;
    Ok(MmiEstimate {
        value,
        basis: MmiBasis::Pga,
        sigma: WORDEN_PGA[5],
        conversion_model: "worden2012_california_pga_to_mmi".to_owned(),
        clipped,
    })
}

/// Worden et al. (2012) MMI from PGV in cm/s.
pub fn mmi_from_pgv(pgv_cm_s: f64) -> Result<MmiEstimate, ProductError> {
    let (value, clipped) = worden(pgv_cm_s, WORDEN_PGV)?;
    Ok(MmiEstimate {
        value,
        basis: MmiBasis::Pgv,
        sigma: WORDEN_PGV[5],
        conversion_model: "worden2012_california_pgv_to_mmi".to_owned(),
        clipped,
    })
}

/// How a JMA intensity value was produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JmaProvenance {
    /// A causal real-time approximation.
    CausalApproximation,
    /// The finalized offline frequency-domain reference.
    FinalizedReference,
    /// A value published by an agency.
    AgencyProvided,
}

/// A JMA instrumental intensity value and its class.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JmaIntensity {
    /// Measured intensity.
    pub measured_intensity: f64,
    /// Ten-degree class label.
    pub intensity_class: String,
    /// Acceleration exceeded for a cumulative 0.3 s, in cm/s^2.
    pub a0_cm_s2: f64,
    /// How this value was produced.
    pub provenance: JmaProvenance,
}

/// Maps a JMA measured intensity to its ten-degree class label.
#[must_use]
pub fn jma_class(measured_intensity: f64) -> &'static str {
    const THRESHOLDS: [(f64, &str); 9] = [
        (0.5, "0"),
        (1.5, "1"),
        (2.5, "2"),
        (3.5, "3"),
        (4.5, "4"),
        (5.0, "5-"),
        (5.5, "5+"),
        (6.0, "6-"),
        (6.5, "6+"),
    ];
    for (limit, label) in THRESHOLDS {
        if measured_intensity < limit {
            return label;
        }
    }
    "7"
}

/// An intensity value on a named scale.
///
/// There is no untagged intensity: a caller must match on the scale, which
/// makes silently treating an MMI value as a JMA value impossible.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "scale")]
pub enum IntensityEstimate {
    /// Modified Mercalli Intensity.
    #[serde(rename = "MMI")]
    Mmi(MmiEstimate),
    /// JMA instrumental intensity.
    #[serde(rename = "JMA_instrumental_intensity")]
    Jma(JmaIntensity),
}

impl IntensityEstimate {
    /// Stable scale label.
    #[must_use]
    pub const fn scale_label(&self) -> &'static str {
        match self {
            Self::Mmi(_) => "MMI",
            Self::Jma(_) => "JMA_instrumental_intensity",
        }
    }

    /// The numeric value on its own scale.
    ///
    /// The value is only meaningful together with [`Self::scale_label`]; the
    /// two scales are not comparable.
    #[must_use]
    pub fn value(&self) -> f64 {
        match self {
            Self::Mmi(estimate) => estimate.value,
            Self::Jma(estimate) => estimate.measured_intensity,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pgv_anchor_matches_the_published_table() {
        let pgv = 10.0_f64.powf((6.0 - 2.89) / 3.16);
        assert!((pgv - 9.64).abs() < 0.1);
        assert!((mmi_from_pgv(pgv).unwrap().value - 6.0).abs() < 1e-9);
    }

    #[test]
    fn pga_anchor_matches_the_published_table() {
        let pga = 10.0_f64.powf((6.0 + 1.60) / 3.70);
        assert!((pga / 980.665 * 100.0 - 11.55).abs() < 0.3);
        assert!((mmi_from_pga(pga).unwrap().value - 6.0).abs() < 1e-9);
    }

    #[test]
    fn branches_are_nearly_continuous_at_the_breakpoint() {
        for (breakpoint, convert) in [
            (
                1.57_f64,
                mmi_from_pga as fn(f64) -> Result<MmiEstimate, ProductError>,
            ),
            (
                0.53_f64,
                mmi_from_pgv as fn(f64) -> Result<MmiEstimate, ProductError>,
            ),
        ] {
            let below = convert(10.0_f64.powf(breakpoint - 1e-9)).unwrap().value;
            let above = convert(10.0_f64.powf(breakpoint + 1e-9)).unwrap().value;
            assert!((above - below).abs() < 0.01);
        }
    }

    #[test]
    fn conversion_is_monotonic_in_amplitude() {
        let values: Vec<f64> = [1.0, 10.0, 100.0, 500.0]
            .into_iter()
            .map(|amplitude| mmi_from_pga(amplitude).unwrap().value)
            .collect();
        for pair in values.windows(2) {
            assert!(pair[1] >= pair[0]);
        }
    }

    #[test]
    fn clipping_is_reported() {
        let low = mmi_from_pga(1e-9).unwrap();
        let high = mmi_from_pga(1e12).unwrap();
        assert!((low.value - MMI_MINIMUM).abs() < f64::EPSILON && low.clipped);
        assert!((high.value - MMI_MAXIMUM).abs() < f64::EPSILON && high.clipped);
    }

    #[test]
    fn the_two_bases_stay_distinguishable() {
        let from_pga = mmi_from_pga(100.0).unwrap();
        let from_pgv = mmi_from_pgv(10.0).unwrap();
        assert_ne!(from_pga.basis, from_pgv.basis);
        assert_ne!(from_pga.conversion_model, from_pgv.conversion_model);
        assert!((from_pga.sigma - 0.66).abs() < 1e-12);
        assert!((from_pgv.sigma - 0.63).abs() < 1e-12);
    }

    #[test]
    fn non_positive_amplitudes_are_rejected() {
        assert!(mmi_from_pga(0.0).is_err());
        assert!(mmi_from_pga(-1.0).is_err());
        assert!(mmi_from_pga(f64::NAN).is_err());
    }

    #[test]
    fn jma_class_boundaries_are_correct() {
        let cases = [
            (0.4, "0"),
            (0.5, "1"),
            (1.5, "2"),
            (2.5, "3"),
            (3.5, "4"),
            (4.5, "5-"),
            (5.0, "5+"),
            (5.5, "6-"),
            (6.0, "6+"),
            (6.5, "7"),
            (7.3, "7"),
        ];
        for (value, expected) in cases {
            assert_eq!(jma_class(value), expected);
        }
    }

    #[test]
    fn the_two_scales_cannot_be_interchanged() {
        let mmi = IntensityEstimate::Mmi(mmi_from_pga(100.0).unwrap());
        let jma = IntensityEstimate::Jma(JmaIntensity {
            measured_intensity: 4.9,
            intensity_class: jma_class(4.9).to_owned(),
            a0_cm_s2: 99.6,
            provenance: JmaProvenance::FinalizedReference,
        });
        assert_ne!(mmi.scale_label(), jma.scale_label());

        // A serialized value always names its scale, so a reader cannot take
        // one for the other.
        let text = serde_json::to_string(&mmi).unwrap();
        assert!(text.contains("\"scale\":\"MMI\""));
        let text = serde_json::to_string(&jma).unwrap();
        assert!(text.contains("\"scale\":\"JMA_instrumental_intensity\""));
    }

    #[test]
    fn intensity_round_trips_through_json() {
        let original = IntensityEstimate::Mmi(mmi_from_pgv(9.64).unwrap());
        let text = serde_json::to_string(&original).unwrap();
        let parsed: IntensityEstimate = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed, original);
        assert!((parsed.value() - original.value()).abs() < 1e-12);
    }
}
