//! Field magnitude and intensity colour mapping, `planning/14` sections 5.4
//! to 5.6.
//!
//! Two rules drive everything here.
//!
//! Display domains are **fixed**, never derived from the frame being drawn.
//! Auto-scaling per frame destroys comparability across time and between
//! events: the same colour would mean a different acceleration in consecutive
//! frames, and an operator could not learn the scale. Values outside the
//! domain clamp and are reported as clamped rather than silently flattened.
//!
//! Continuous physical measures use a ramp that is monotonic in lightness, so
//! on a dark instrument brightness reads directly as intensity. Intensity
//! classes are ordinal, so they step rather than interpolate.

use crate::color::Rgb;

/// Anchors of the continuous field ramp, section 5.4.
///
/// The cool-to-hot progression keeps blue and teal in the lower half of the
/// frozen replay's occupied range before moving through green, amber, and
/// orange. The displayed domain remains fixed; only the perceptual spacing of
/// its anchors changes. Plain sRGB interpolation remains monotonic in L*,
/// which `ramp_is_monotonic_in_lightness` verifies across the whole domain.
const FIELD_ANCHORS: [(f64, Rgb); 10] = [
    (0.00, Rgb::new(0x07, 0x1B, 0x38)),
    (0.20, Rgb::new(0x0E, 0x3F, 0x6E)),
    (0.40, Rgb::new(0x12, 0x52, 0x76)),
    (0.60, Rgb::new(0x12, 0x6A, 0x84)),
    (0.70, Rgb::new(0x19, 0x83, 0x6F)),
    (0.78, Rgb::new(0x3F, 0x97, 0x60)),
    (0.84, Rgb::new(0x8A, 0xA3, 0x4F)),
    (0.90, Rgb::new(0xC9, 0xA4, 0x41)),
    (0.96, Rgb::new(0xEF, 0x9C, 0x3D)),
    (1.00, Rgb::new(0xFF, 0xE9, 0xB0)),
];

/// Samples the continuous field ramp at `t`, clamped to `[0, 1]`.
#[must_use]
pub fn field_colour(t: f64) -> Rgb {
    let position = if t.is_finite() {
        t.clamp(0.0, 1.0)
    } else {
        0.0
    };
    for pair in FIELD_ANCHORS.windows(2) {
        let (low_t, low_c) = pair[0];
        let (high_t, high_c) = pair[1];
        if position <= high_t {
            let span = high_t - low_t;
            let local = if span > 0.0 {
                (position - low_t) / span
            } else {
                0.0
            };
            return low_c.lerp(high_c, local);
        }
    }
    FIELD_ANCHORS[FIELD_ANCHORS.len() - 1].1
}

/// A physical measure with a fixed logarithmic display domain, section 5.4.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Measure {
    /// Peak ground acceleration, cm/s^2.
    Pga,
    /// Peak ground velocity, cm/s.
    Pgv,
}

impl Measure {
    /// Inclusive display domain as `(low, high)` in the measure's own units.
    #[must_use]
    pub const fn domain(self) -> (f64, f64) {
        match self {
            Self::Pga => (0.1, 1000.0),
            Self::Pgv => (0.01, 100.0),
        }
    }

    /// Multiplier from an explicitly identified legacy grid into this ramp's
    /// centimetre-based units. Unknown units and other measures cannot be painted.
    #[must_use]
    pub fn legacy_unit_scale(self, label: &str, units: &str) -> Option<f64> {
        match self {
            Self::Pga if label.eq_ignore_ascii_case("PGA") => match units {
                "cm/s^2" | "cm/s²" => Some(1.0),
                "m/s^2" | "m/s²" => Some(100.0),
                _ => None,
            },
            Self::Pgv if label.eq_ignore_ascii_case("PGV") => match units {
                "cm/s" => Some(1.0),
                "m/s" => Some(100.0),
                _ => None,
            },
            _ => None,
        }
    }

    /// Unit label shown in the legend.
    #[must_use]
    pub const fn units(self) -> &'static str {
        match self {
            Self::Pga => "cm/s\u{b2}",
            Self::Pgv => "cm/s",
        }
    }
}

/// Where a value fell relative to the fixed display domain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Clamped {
    /// Inside the domain.
    Within,
    /// Below the low end; drawn at `t = 0` and flagged in the legend.
    BelowScale,
    /// Above the high end; drawn at `t = 1` and flagged in the legend.
    AboveScale,
}

/// Normalises a measured value onto `[0, 1]` using the fixed log domain.
///
/// Returns the clamp state alongside the position so the legend can report
/// "N cells above scale" instead of pretending the extreme did not occur.
#[must_use]
pub fn normalise(measure: Measure, value: f64) -> (f64, Clamped) {
    let (low, high) = measure.domain();
    if !value.is_finite() || value <= 0.0 {
        return (0.0, Clamped::BelowScale);
    }
    let span = high.log10() - low.log10();
    let position = (value.log10() - low.log10()) / span;
    if position < 0.0 {
        (0.0, Clamped::BelowScale)
    } else if position > 1.0 {
        (1.0, Clamped::AboveScale)
    } else {
        (position, Clamped::Within)
    }
}

/// The ten Modified Mercalli display classes, section 5.5.
///
/// Intensity is ordinal, so it renders stepped. Interpolating between classes
/// would invent intermediate intensities the product never reported.
const MMI_CLASSES: [Rgb; 10] = [
    Rgb::new(0x07, 0x1B, 0x38),
    Rgb::new(0x0E, 0x3F, 0x6E),
    Rgb::new(0x12, 0x52, 0x76),
    Rgb::new(0x12, 0x6A, 0x84),
    Rgb::new(0x19, 0x83, 0x6F),
    Rgb::new(0x3F, 0x97, 0x60),
    Rgb::new(0x8A, 0xA3, 0x4F),
    Rgb::new(0xC9, 0xA4, 0x41),
    Rgb::new(0xEF, 0x9C, 0x3D),
    Rgb::new(0xFF, 0xE9, 0xB0),
];

/// Roman labels for the intensity classes.
const MMI_LABELS: [&str; 10] = ["I", "II", "III", "IV", "V", "VI", "VII", "VIII", "IX", "X+"];

/// Colour for an MMI value, stepped into its class.
///
/// Values below I clamp to class I and values above X clamp to the X+ class.
#[must_use]
pub fn mmi_colour(value: f64) -> Rgb {
    MMI_CLASSES[mmi_class_index(value)]
}

/// Roman label for an MMI value.
#[must_use]
pub fn mmi_label(value: f64) -> &'static str {
    MMI_LABELS[mmi_class_index(value)]
}

/// Zero-based class index for an MMI value, `0` for I through `9` for X+.
#[must_use]
pub fn mmi_class_index(value: f64) -> usize {
    if !value.is_finite() {
        return 0;
    }
    // MMI I covers everything up to 2.0, and each subsequent integer opens a
    // new class, so the class is the floor minus one, bounded at both ends.
    // Walking integer boundaries keeps this free of a float-to-index
    // conversion, so no rounding mode can shift a class edge.
    let mut index = 0;
    for boundary in 2..=10_u8 {
        if value >= f64::from(boundary) {
            index = usize::from(boundary) - 1;
        }
    }
    index.min(MMI_CLASSES.len() - 1)
}

/// Legend entries for the intensity scale, in display order.
#[must_use]
pub fn mmi_legend() -> Vec<(&'static str, Rgb)> {
    MMI_LABELS.iter().copied().zip(MMI_CLASSES).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::{delta_e76, lightness};

    /// The central law of section 5.4: brightness reads as intensity, so
    /// lightness must never fall as the value rises. Sampled across the whole
    /// domain rather than at the anchors, because a bad anchor pair would
    /// otherwise hide between two good ones.
    #[test]
    fn ramp_is_monotonic_in_lightness() {
        const SAMPLES: u32 = 32;
        let mut previous = lightness(field_colour(0.0));
        for step in 1..=SAMPLES {
            let t = f64::from(step) / f64::from(SAMPLES);
            let current = lightness(field_colour(t));
            assert!(
                current >= previous - 0.5,
                "lightness fell at t={t:.3}: {previous:.2} then {current:.2}"
            );
            previous = current;
        }
    }

    #[test]
    fn ramp_spans_a_wide_lightness_range() {
        let low = lightness(field_colour(0.0));
        let high = lightness(field_colour(1.0));
        assert!(
            low < 15.0,
            "ramp floor should sit near the canvas, got {low:.1}"
        );
        assert!(
            high > 80.0,
            "ramp ceiling should be the brightest thing, got {high:.1}"
        );
    }

    #[test]
    fn ramp_reproduces_its_specification_anchors() {
        for (t, expected) in FIELD_ANCHORS {
            assert_eq!(field_colour(t), expected, "anchor at t={t}");
        }
    }

    /// The reference replay occupies the upper part of the fixed PGA domain.
    /// It must still show a useful spatial gradient rather than collapsing to
    /// one hot hue. These values are rounded representatives of the frozen
    /// source-prediction distribution, not a frame-derived display domain.
    #[test]
    fn representative_upper_domain_values_remain_perceptually_separated() {
        let values = [26.0, 63.0, 160.0, 687.0];
        let colours: Vec<Rgb> = values
            .into_iter()
            .map(|value| field_colour(normalise(Measure::Pga, value).0))
            .collect();

        for pair in colours.windows(2) {
            let separation = delta_e76(pair[0], pair[1]);
            assert!(
                separation >= 15.0,
                "representative field colours {} and {} differ by only {separation:.2}",
                pair[0].to_hex(),
                pair[1].to_hex()
            );
        }
    }

    #[test]
    fn ramp_clamps_out_of_range_and_non_finite_inputs() {
        assert_eq!(field_colour(-1.0), field_colour(0.0));
        assert_eq!(field_colour(2.0), field_colour(1.0));
        assert_eq!(field_colour(f64::NAN), field_colour(0.0));
    }

    /// Fixed domains are the point: the same value must map to the same colour
    /// regardless of what else is on screen.
    #[test]
    fn normalisation_uses_the_fixed_domain_endpoints() {
        let (low, high) = Measure::Pga.domain();
        assert_eq!(normalise(Measure::Pga, low), (0.0, Clamped::Within));
        let (position, state) = normalise(Measure::Pga, high);
        assert!((position - 1.0).abs() < 1e-12);
        assert_eq!(state, Clamped::Within);

        // 0.1 to 1000 cm/s^2 is four decades, so 10 cm/s^2 sits at the midpoint.
        let (mid, _) = normalise(Measure::Pga, 10.0);
        assert!((mid - 0.5).abs() < 1e-12, "midpoint was {mid}");
    }

    #[test]
    fn out_of_domain_values_clamp_and_report_themselves() {
        assert_eq!(normalise(Measure::Pga, 5000.0), (1.0, Clamped::AboveScale));
        assert_eq!(normalise(Measure::Pga, 0.001), (0.0, Clamped::BelowScale));
        assert_eq!(normalise(Measure::Pgv, 1e6), (1.0, Clamped::AboveScale));
    }

    /// A non-positive or non-finite amplitude has no logarithm. It must resolve
    /// to the bottom of the scale and say so, never produce a NaN position.
    #[test]
    fn non_physical_values_resolve_below_scale() {
        for value in [0.0, -1.0, f64::NAN, f64::NEG_INFINITY] {
            let (position, state) = normalise(Measure::Pga, value);
            assert!(position.is_finite());
            assert_eq!(state, Clamped::BelowScale, "value {value}");
        }
    }

    #[test]
    fn both_measures_are_four_decades_wide() {
        for measure in [Measure::Pga, Measure::Pgv] {
            let (low, high) = measure.domain();
            let decades = high.log10() - low.log10();
            assert!(
                (decades - 4.0).abs() < 1e-12,
                "{measure:?} spans {decades} decades"
            );
        }
    }

    /// Section 5.5: adjacent intensity classes must be perceptually separated,
    /// or a one-step difference in a reported intensity would be invisible.
    #[test]
    fn adjacent_intensity_classes_are_perceptually_separated() {
        for pair in MMI_CLASSES.windows(2) {
            let separation = delta_e76(pair[0], pair[1]);
            assert!(
                separation >= 8.0,
                "{} and {} differ by only {separation:.2}",
                pair[0].to_hex(),
                pair[1].to_hex()
            );
        }
    }

    #[test]
    fn intensity_classes_also_rise_in_lightness() {
        let mut previous = lightness(MMI_CLASSES[0]);
        for colour in MMI_CLASSES.iter().skip(1) {
            let current = lightness(*colour);
            assert!(
                current > previous,
                "intensity lightness fell at {}",
                colour.to_hex()
            );
            previous = current;
        }
    }

    #[test]
    fn intensity_steps_rather_than_interpolating() {
        // Everything inside one integer class shares one colour.
        assert_eq!(mmi_colour(6.0), mmi_colour(6.9));
        assert_ne!(mmi_colour(6.9), mmi_colour(7.0));
    }

    #[test]
    fn intensity_class_boundaries_and_labels_line_up() {
        assert_eq!(mmi_label(1.0), "I");
        assert_eq!(mmi_label(1.9), "I");
        assert_eq!(mmi_label(2.0), "II");
        assert_eq!(mmi_label(7.2), "VII");
        assert_eq!(mmi_label(10.0), "X+");
        assert_eq!(mmi_label(12.0), "X+");
    }

    #[test]
    fn intensity_clamps_outside_the_scale_instead_of_indexing_out_of_bounds() {
        assert_eq!(mmi_class_index(-5.0), 0);
        assert_eq!(mmi_class_index(0.0), 0);
        assert_eq!(mmi_class_index(1e9), 9);
        assert_eq!(mmi_class_index(f64::NAN), 0);
    }

    #[test]
    fn the_legend_covers_every_class_exactly_once() {
        let legend = mmi_legend();
        assert_eq!(legend.len(), MMI_CLASSES.len());
        for (index, (label, colour)) in legend.iter().enumerate() {
            assert_eq!(*label, MMI_LABELS[index]);
            assert_eq!(*colour, MMI_CLASSES[index]);
        }
    }

    /// The intensity classes are drawn from the same family as the continuous
    /// ramp so the two surfaces feel like one instrument.
    #[test]
    fn intensity_endpoints_share_the_continuous_ramp_family() {
        assert_eq!(MMI_CLASSES[0], field_colour(0.0));
        assert_eq!(MMI_CLASSES[MMI_CLASSES.len() - 1], field_colour(1.0));
    }
}
