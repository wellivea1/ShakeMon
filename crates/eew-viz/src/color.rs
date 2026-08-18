//! Colour representation and the perceptual maths the design laws rely on.
//!
//! The design specification states properties that must hold rather than
//! colours that happen to look right: the field ramp is monotonic in
//! lightness, adjacent intensity classes are perceptually separated, and text
//! meets contrast floors. Those are only checkable if the perceptual
//! conversions live in the code under test, so they are implemented here
//! rather than asserted from a table.

/// An 8-bit sRGB colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb {
    /// Red channel.
    pub r: u8,
    /// Green channel.
    pub g: u8,
    /// Blue channel.
    pub b: u8,
}

impl Rgb {
    /// Builds a colour from channel values.
    #[must_use]
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    /// Parses `#RRGGBB` or `RRGGBB`.
    ///
    /// Returns `None` rather than panicking so a malformed token is a test
    /// failure with a readable message instead of an abort.
    #[must_use]
    pub fn from_hex(text: &str) -> Option<Self> {
        let hex = text.strip_prefix('#').unwrap_or(text);
        if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let value = u32::from_str_radix(hex, 16).ok()?;
        Some(Self::new(
            u8::try_from((value >> 16) & 0xFF).ok()?,
            u8::try_from((value >> 8) & 0xFF).ok()?,
            u8::try_from(value & 0xFF).ok()?,
        ))
    }

    /// Renders as `#RRGGBB`.
    #[must_use]
    pub fn to_hex(self) -> String {
        format!("#{:02X}{:02X}{:02X}", self.r, self.g, self.b)
    }

    /// Linear interpolation in sRGB space.
    ///
    /// The ramp anchors in the specification were chosen so that plain sRGB
    /// interpolation between them stays monotonic in lightness, which the ramp
    /// law test verifies. Interpolating in a perceptual space instead would
    /// change the published anchor colours.
    #[must_use]
    pub fn lerp(self, other: Self, t: f64) -> Self {
        let clamped = t.clamp(0.0, 1.0);
        let mix = |a: u8, b: u8| -> u8 {
            to_channel(f64::from(a) + (f64::from(b) - f64::from(a)) * clamped)
        };
        Self::new(
            mix(self.r, other.r),
            mix(self.g, other.g),
            mix(self.b, other.b),
        )
    }

    /// Scales chroma toward the achromatic axis, preserving lightness.
    ///
    /// Used for the staleness encoding, which drains colour without changing
    /// how bright a cell reads.
    ///
    /// The mix happens in **linear light**, not in gamma-encoded sRGB. L* is a
    /// function of relative luminance, so mixing toward the linear luminance
    /// holds L* fixed; mixing gamma-encoded channels toward a gamma-encoded
    /// luma does not, and drops a saturated red by around ten L* units.
    #[must_use]
    pub fn desaturate(self, amount: f64) -> Self {
        let factor = 1.0 - amount.clamp(0.0, 1.0);
        let luminance = relative_luminance(self);
        let mix = |channel: u8| -> u8 {
            let linear = linearize(channel);
            delinearize(luminance + (linear - luminance) * factor)
        };
        Self::new(mix(self.r), mix(self.g), mix(self.b))
    }

    /// Composites `self` over `under` at the given alpha.
    #[must_use]
    pub fn over(self, under: Self, alpha: f64) -> Self {
        under.lerp(self, alpha.clamp(0.0, 1.0))
    }
}

/// Converts a value already rounded and clamped into a channel.
///
/// The clamp and the round happen here, so the conversion is total: every
/// finite input lands on an exact integer inside the channel domain, and a
/// non-finite input resolves to zero rather than an unspecified value.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the value is rounded and clamped to [0, 255] immediately before the conversion"
)]
fn to_channel(value: f64) -> u8 {
    if !value.is_finite() {
        return 0;
    }
    value.round().clamp(0.0, 255.0) as u8
}

/// Converts an sRGB channel to linear light.
#[must_use]
fn linearize(channel: u8) -> f64 {
    let value = f64::from(channel) / 255.0;
    if value <= 0.040_45 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

/// Converts linear light back to an 8-bit sRGB channel.
#[must_use]
fn delinearize(value: f64) -> u8 {
    let clamped = value.clamp(0.0, 1.0);
    let encoded = if clamped <= 0.003_130_8 {
        clamped * 12.92
    } else {
        1.055 * clamped.powf(1.0 / 2.4) - 0.055
    };
    to_channel(encoded * 255.0)
}

/// WCAG relative luminance.
#[must_use]
pub fn relative_luminance(colour: Rgb) -> f64 {
    0.2126 * linearize(colour.r) + 0.7152 * linearize(colour.g) + 0.0722 * linearize(colour.b)
}

/// WCAG 2.x contrast ratio between two colours, always at least 1.0.
#[must_use]
pub fn contrast_ratio(a: Rgb, b: Rgb) -> f64 {
    let first = relative_luminance(a);
    let second = relative_luminance(b);
    let (lighter, darker) = if first >= second {
        (first, second)
    } else {
        (second, first)
    };
    (lighter + 0.05) / (darker + 0.05)
}

/// A CIE L*a*b* colour under the D65 illuminant.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Lab {
    /// Lightness, nominally 0 to 100.
    pub l: f64,
    /// Green/red axis.
    pub a: f64,
    /// Blue/yellow axis.
    pub b: f64,
}

/// Converts sRGB to CIE L*a*b* under D65.
#[must_use]
pub fn to_lab(colour: Rgb) -> Lab {
    let (r, g, b) = (
        linearize(colour.r),
        linearize(colour.g),
        linearize(colour.b),
    );

    // sRGB to CIE XYZ, D65 reference white.
    let x = 0.412_456_4 * r + 0.357_576_1 * g + 0.180_437_5 * b;
    let y = 0.212_672_9 * r + 0.715_152_2 * g + 0.072_175_0 * b;
    let z = 0.019_333_9 * r + 0.119_192_0 * g + 0.950_304_1 * b;

    const WHITE_X: f64 = 0.950_47;
    const WHITE_Y: f64 = 1.0;
    const WHITE_Z: f64 = 1.088_83;

    fn pivot(value: f64) -> f64 {
        const EPSILON: f64 = 216.0 / 24_389.0;
        const KAPPA: f64 = 24_389.0 / 27.0;
        if value > EPSILON {
            value.cbrt()
        } else {
            (KAPPA * value + 16.0) / 116.0
        }
    }

    let fx = pivot(x / WHITE_X);
    let fy = pivot(y / WHITE_Y);
    let fz = pivot(z / WHITE_Z);

    Lab {
        l: 116.0 * fy - 16.0,
        a: 500.0 * (fx - fy),
        b: 200.0 * (fy - fz),
    }
}

/// Lightness alone, for the ramp monotonicity law.
#[must_use]
pub fn lightness(colour: Rgb) -> f64 {
    to_lab(colour).l
}

/// CIE76 colour difference.
///
/// CIE76 is deliberate: the separation law only needs a stable, well-defined
/// distance with a documented threshold, and CIE76 is simple enough that a
/// reader can confirm the test means what it says.
#[must_use]
pub fn delta_e76(first: Rgb, second: Rgb) -> f64 {
    let a = to_lab(first);
    let b = to_lab(second);
    ((a.l - b.l).powi(2) + (a.a - b.a).powi(2) + (a.b - b.b).powi(2)).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_round_trips() {
        let colour = Rgb::from_hex("#41C6F2").expect("valid hex");
        assert_eq!(colour, Rgb::new(0x41, 0xC6, 0xF2));
        assert_eq!(colour.to_hex(), "#41C6F2");
        assert_eq!(Rgb::from_hex("41C6F2"), Some(colour));
    }

    #[test]
    fn malformed_hex_is_rejected_rather_than_panicking() {
        assert!(Rgb::from_hex("#12345").is_none());
        assert!(Rgb::from_hex("#GGGGGG").is_none());
        assert!(Rgb::from_hex("").is_none());
    }

    #[test]
    fn known_luminance_anchors() {
        assert!((relative_luminance(Rgb::new(255, 255, 255)) - 1.0).abs() < 1e-9);
        assert!(relative_luminance(Rgb::new(0, 0, 0)).abs() < 1e-9);
    }

    #[test]
    fn contrast_matches_the_wcag_extremes() {
        let ratio = contrast_ratio(Rgb::new(255, 255, 255), Rgb::new(0, 0, 0));
        assert!(
            (ratio - 21.0).abs() < 1e-6,
            "black on white is 21:1, got {ratio}"
        );
        let same = contrast_ratio(Rgb::new(90, 90, 90), Rgb::new(90, 90, 90));
        assert!((same - 1.0).abs() < 1e-9);
    }

    #[test]
    fn contrast_is_symmetric() {
        let a = Rgb::new(0x0C, 0x0F, 0x14);
        let b = Rgb::new(0xE9, 0xED, 0xF2);
        assert!((contrast_ratio(a, b) - contrast_ratio(b, a)).abs() < 1e-12);
    }

    #[test]
    fn lab_anchors_are_correct() {
        let white = to_lab(Rgb::new(255, 255, 255));
        assert!(
            (white.l - 100.0).abs() < 0.01,
            "white L* is 100, got {}",
            white.l
        );
        assert!(white.a.abs() < 0.01 && white.b.abs() < 0.01);
        assert!(lightness(Rgb::new(0, 0, 0)).abs() < 0.01);

        // Mid grey sits near L* 53.6, the standard check on the transfer curve.
        let grey = lightness(Rgb::new(128, 128, 128));
        assert!((grey - 53.6).abs() < 0.5, "mid grey L* {grey}");
    }

    #[test]
    fn delta_e_is_zero_for_identical_colours_and_positive_otherwise() {
        let colour = Rgb::new(0x94, 0x23, 0x5E);
        assert!(delta_e76(colour, colour) < 1e-12);
        assert!(delta_e76(colour, Rgb::new(0xF8, 0xDE, 0x5C)) > 50.0);
    }

    #[test]
    fn lerp_hits_both_endpoints_and_the_midpoint() {
        let a = Rgb::new(0, 0, 0);
        let b = Rgb::new(255, 255, 255);
        assert_eq!(a.lerp(b, 0.0), a);
        assert_eq!(a.lerp(b, 1.0), b);
        assert_eq!(a.lerp(b, 0.5), Rgb::new(128, 128, 128));
    }

    #[test]
    fn lerp_clamps_out_of_range_parameters() {
        let a = Rgb::new(10, 20, 30);
        let b = Rgb::new(200, 210, 220);
        assert_eq!(a.lerp(b, -5.0), a);
        assert_eq!(a.lerp(b, 5.0), b);
    }

    #[test]
    fn desaturation_preserves_lightness_and_removes_chroma() {
        let colour = Rgb::new(0xF0, 0x45, 0x4F);
        let drained = colour.desaturate(1.0);
        assert!(
            drained.r == drained.g && drained.g == drained.b,
            "fully achromatic"
        );
        let before = lightness(colour);
        let after = lightness(drained);
        assert!(
            (before - after).abs() < 0.5,
            "linear-light mixing must hold L* to rounding: {before} vs {after}"
        );
        assert_eq!(colour.desaturate(0.0), colour);
    }
}
