//! The Console palette from `planning/14` sections 5.1 to 5.3.
//!
//! These are the single source of truth for colour. The legend is generated
//! from the same tokens that paint the map, so the two cannot drift, and the
//! contrast laws in `tests` are computed from these values rather than from a
//! copy of them.

use crate::color::Rgb;

/// Parses a specification hex literal at construction.
///
/// A malformed literal is a programming error in this file rather than a
/// runtime condition, but returning a colour keeps the constructor usable in
/// `const`-like contexts without panicking machinery.
macro_rules! hex {
    ($value:literal) => {
        Rgb::new(
            (($value as u32) >> 16 & 0xFF) as u8,
            (($value as u32) >> 8 & 0xFF) as u8,
            ($value as u32 & 0xFF) as u8,
        )
    };
}

/// Neutral surfaces and text, section 5.1.
pub mod neutral {
    use super::Rgb;

    /// App background, map base, and stroke casing.
    pub const CANVAS: Rgb = hex!(0x0C0F14);
    /// Panel background.
    pub const SURFACE_1: Rgb = hex!(0x12161D);
    /// Group boxes, inputs, table headers.
    pub const SURFACE_2: Rgb = hex!(0x1A202B);
    /// Popovers, menus, tooltips.
    pub const SURFACE_3: Rgb = hex!(0x242C3A);
    /// Region separators.
    pub const HAIRLINE: Rgb = hex!(0x2A323F);
    /// Interactive control borders.
    pub const BORDER_STRONG: Rgb = hex!(0x3D4757);
    /// Map graticule.
    pub const GRID_LINE: Rgb = hex!(0x1E252F);
    /// Values and body text.
    pub const TEXT_PRIMARY: Rgb = hex!(0xE9EDF2);
    /// Labels.
    pub const TEXT_SECONDARY: Rgb = hex!(0xA8B2BF);
    /// Section headers and de-emphasis.
    pub const TEXT_TERTIARY: Rgb = hex!(0x6C7684);
    /// Disabled controls only.
    pub const TEXT_DISABLED: Rgb = hex!(0x49525F);
    /// Focus ring, chrome selection, links.
    pub const ACCENT: Rgb = hex!(0x6CB6FF);
    /// Selected row background.
    pub const SELECTION_BG: Rgb = hex!(0x173252);
}

/// Chrome status colours, section 5.2.
///
/// These never paint the map data plane. The separation is planar: semantic
/// colours stay in chrome, phase colours stay on the map, which is what keeps
/// the chrome warning amber and the S-phase amber unambiguous.
pub mod status {
    use super::Rgb;

    /// Healthy pipeline stage.
    pub const OK: Rgb = hex!(0x41BE84);
    /// Healthy background wash.
    pub const OK_DIM: Rgb = hex!(0x0F241B);
    /// Degraded or stale.
    pub const WARN: Rgb = hex!(0xE3BE6A);
    /// Degraded background wash, and the disclaimer strip.
    pub const WARN_DIM: Rgb = hex!(0x292112);
    /// Stage failure, clipping, decision issue.
    pub const FAIL: Rgb = hex!(0xEF6270);
    /// Failure background wash.
    pub const FAIL_DIM: Rgb = hex!(0x2B151A);
    /// Updates and neutral notices.
    pub const INFO: Rgb = hex!(0x6CB6FF);
    /// Notice background wash.
    pub const INFO_DIM: Rgb = hex!(0x14263C);
}

/// Map data-plane hues, section 5.3.
///
/// Each hue carries exactly one meaning on the map.
pub mod map {
    use super::Rgb;

    /// P phase: fronts, bands, labels.
    pub const PHASE_P: Rgb = hex!(0x41C6F2);
    /// S phase: fronts, bands, labels.
    ///
    /// Violet, not the amber this started as. The amber measured 3.05 delta-E
    /// from the field ramp at t = 0.88 — indistinguishable — so an S front
    /// crossing a strongly shaken region kept its dash but lost its identity as
    /// a colour. The field ramp is a warm monotonic-lightness family by
    /// construction (section 5.4), which is what makes a cool hue permanently
    /// safe here rather than safe by coincidence.
    pub const PHASE_S: Rgb = hex!(0xB287FF);
    /// Rupture patches.
    pub const RUPTURE: Rgb = hex!(0xF0454F);
    /// Hypocentre marker and pin brackets.
    pub const MARKER: Rgb = hex!(0xFFFFFF);
}

/// Muted cartographic-context colours, `planning/16` section 8.
///
/// These colours are presentation aids, not data-plane hues. They deliberately
/// stay in the neutral blue-grey family so land, water, boundaries, and place
/// names cannot be mistaken for phase, rupture, intensity, or status state.
pub mod context {
    use super::Rgb;

    /// Ocean and inland-water fill inside the fitted geographic content.
    pub const WATER: Rgb = hex!(0x101820);
    /// Land fill.
    pub const LAND: Rgb = hex!(0x1A2028);
    /// Coastline stroke.
    pub const COASTLINE: Rgb = hex!(0x596575);
    /// Administrative-boundary stroke; pattern, not hue, carries class.
    pub const BOUNDARY: Rgb = hex!(0x46515F);
    /// Place labels.
    pub const LABEL: Rgb = hex!(0x8993A0);
}

/// Which meaning a map hue is budgeted to.
///
/// Naming the budget in the type system makes the one-hue-one-meaning rule
/// checkable rather than a convention someone has to remember.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MapHue {
    /// Compressional phase.
    PhaseP,
    /// Shear phase.
    PhaseS,
    /// Rupture surface.
    Rupture,
    /// Hypocentre and pinned-target marks.
    Marker,
}

impl MapHue {
    /// The colour budgeted to this meaning.
    #[must_use]
    pub const fn colour(self) -> Rgb {
        match self {
            Self::PhaseP => map::PHASE_P,
            Self::PhaseS => map::PHASE_S,
            Self::Rupture => map::RUPTURE,
            Self::Marker => map::MARKER,
        }
    }

    /// Every budgeted hue, for exhaustiveness checks.
    #[must_use]
    pub const fn all() -> [Self; 4] {
        [Self::PhaseP, Self::PhaseS, Self::Rupture, Self::Marker]
    }
}

/// Stroke casing widths, section 5.3.
///
/// Every phase front is drawn as a `canvas` under-stroke beneath the hue
/// stroke. This guarantees local edge contrast against any field colour
/// underneath, which is what allows the amber S front to cross a hot field
/// region without becoming unreadable. Front legibility must never depend on
/// what the field happens to be.
pub mod casing {
    /// The casing invariant only holds if the under-stroke is wider than the
    /// hue stroke by enough to read. Asserted at compile time, because both
    /// values are constants and a violation should never reach a test run.
    const _: () = {
        assert!(UNDER_STROKE_PX > STROKE_PX);
        assert!((UNDER_STROKE_PX - STROKE_PX) / 2.0 >= 0.5);
    };

    /// Width of the dark under-stroke, in logical pixels.
    pub const UNDER_STROKE_PX: f32 = 4.0;
    /// Width of the coloured stroke, in logical pixels.
    pub const STROKE_PX: f32 = 2.0;
    /// Dash pattern for the S phase: on, off.
    pub const S_DASH_PX: [f32; 2] = [7.0, 4.0];
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::{contrast_ratio, delta_e76};

    #[test]
    fn tokens_match_the_specification_literals() {
        assert_eq!(neutral::CANVAS.to_hex(), "#0C0F14");
        assert_eq!(neutral::TEXT_PRIMARY.to_hex(), "#E9EDF2");
        assert_eq!(map::PHASE_P.to_hex(), "#41C6F2");
        assert_eq!(map::PHASE_S.to_hex(), "#B287FF");
        assert_eq!(map::RUPTURE.to_hex(), "#F0454F");
        assert_eq!(status::WARN.to_hex(), "#E3BE6A");
        assert_eq!(context::LAND.to_hex(), "#1A2028");
        assert_eq!(context::WATER.to_hex(), "#101820");
    }

    #[test]
    fn context_colours_do_not_consume_scientific_or_status_tokens() {
        let context_colours = [
            context::WATER,
            context::LAND,
            context::COASTLINE,
            context::BOUNDARY,
            context::LABEL,
        ];
        let reserved = [
            map::PHASE_P,
            map::PHASE_S,
            map::RUPTURE,
            map::MARKER,
            status::OK,
            status::WARN,
            status::FAIL,
            status::INFO,
        ];
        for colour in context_colours {
            assert!(
                !reserved.contains(&colour),
                "context colour {} reused a reserved token",
                colour.to_hex()
            );
        }
    }

    /// Section 5.1 contrast floors, computed rather than asserted from a table.
    #[test]
    fn text_meets_its_contrast_floors_on_panels() {
        let primary = contrast_ratio(neutral::TEXT_PRIMARY, neutral::SURFACE_1);
        assert!(
            primary >= 10.0,
            "text-primary on surface-1 is {primary:.2}, floor 10"
        );

        let secondary = contrast_ratio(neutral::TEXT_SECONDARY, neutral::SURFACE_1);
        assert!(
            secondary >= 5.5,
            "text-secondary on surface-1 is {secondary:.2}, floor 5.5"
        );
    }

    #[test]
    fn primary_text_holds_up_on_every_surface_level() {
        for (name, surface) in [
            ("canvas", neutral::CANVAS),
            ("surface-1", neutral::SURFACE_1),
            ("surface-2", neutral::SURFACE_2),
            ("surface-3", neutral::SURFACE_3),
        ] {
            let ratio = contrast_ratio(neutral::TEXT_PRIMARY, surface);
            assert!(
                ratio >= 7.0,
                "text-primary on {name} is {ratio:.2}, floor 7"
            );
        }
    }

    /// Section 3.2: adjacent regions differ by exactly one elevation level, so
    /// the levels must be ordered and separated enough to be seen.
    #[test]
    fn elevation_levels_are_ordered_and_distinguishable() {
        let levels = [
            neutral::CANVAS,
            neutral::SURFACE_1,
            neutral::SURFACE_2,
            neutral::SURFACE_3,
        ];
        for pair in levels.windows(2) {
            let (lower, upper) = (pair[0], pair[1]);
            assert!(
                crate::color::lightness(upper) > crate::color::lightness(lower),
                "{} should be lighter than {}",
                upper.to_hex(),
                lower.to_hex()
            );
            let separation = delta_e76(lower, upper);
            assert!(
                separation >= 2.0,
                "{} and {} differ by only {separation:.2}",
                lower.to_hex(),
                upper.to_hex()
            );
        }
    }

    #[test]
    fn hairlines_are_visible_against_the_surfaces_they_separate() {
        for surface in [neutral::SURFACE_1, neutral::CANVAS] {
            let separation = delta_e76(neutral::HAIRLINE, surface);
            assert!(
                separation >= 3.0,
                "hairline against {} is {separation:.2}",
                surface.to_hex()
            );
        }
    }

    /// Section 5.3: the four map hues must be mutually distinguishable.
    #[test]
    fn map_hues_are_mutually_separated() {
        let hues = MapHue::all();
        for (index, first) in hues.iter().enumerate() {
            for second in hues.iter().skip(index + 1) {
                let separation = delta_e76(first.colour(), second.colour());
                assert!(
                    separation >= 25.0,
                    "{first:?} and {second:?} differ by only {separation:.2}"
                );
            }
        }
    }

    /// Section 5.3, the rule the amber S front violated: a budgeted hue has to
    /// be distinguishable from the *field ramp* too, not only from the other
    /// budgeted hues. The ramp is not in the budget, but it covers most of the
    /// map, and a mark the same colour as the surface underneath it identifies
    /// nothing.
    ///
    /// Two thresholds, because two classes of mark are at stake. A stroke is
    /// two pixels wide and its identity *is* its colour, so it must clear the
    /// ramp outright. A cased area mark carries a dark boundary on every side
    /// and is placed by geometry the ramp never produces, so it needs only to
    /// avoid being the same colour.
    #[test]
    fn budgeted_hues_clear_the_field_ramp() {
        for hue in MapHue::all() {
            let closest = (0..=200)
                .map(|step| {
                    delta_e76(
                        hue.colour(),
                        crate::ramp::field_colour(f64::from(step) / 200.0),
                    )
                })
                .fold(f64::MAX, f64::min);
            let floor = match hue {
                // Drawn as area, cased on all sides, on the fault trace.
                MapHue::Rupture => AREA_HUE_RAMP_FLOOR,
                MapHue::PhaseP | MapHue::PhaseS | MapHue::Marker => STROKE_HUE_RAMP_FLOOR,
            };
            assert!(
                closest >= floor,
                "{hue:?} comes within {closest:.2} delta-E of the field ramp, floor {floor}"
            );
        }
    }

    /// The same rule against the stepped intensity classes, which are the other
    /// surface a dominant product can paint.
    #[test]
    fn budgeted_hues_clear_the_intensity_classes() {
        for hue in MapHue::all() {
            let closest = crate::ramp::mmi_legend()
                .into_iter()
                .map(|(_, colour)| delta_e76(hue.colour(), colour))
                .fold(f64::MAX, f64::min);
            let floor = match hue {
                MapHue::Rupture => AREA_HUE_RAMP_FLOOR,
                MapHue::PhaseP | MapHue::PhaseS | MapHue::Marker => STROKE_HUE_RAMP_FLOOR,
            };
            assert!(
                closest >= floor,
                "{hue:?} comes within {closest:.2} delta-E of an intensity class, floor {floor}"
            );
        }
    }

    /// Minimum separation between a stroked mark's hue and any surface colour.
    const STROKE_HUE_RAMP_FLOOR: f64 = 25.0;
    /// Minimum separation for a cased area mark, which geometry also identifies.
    const AREA_HUE_RAMP_FLOOR: f64 = 10.0;

    /// Every phase hue must be legible against its own casing.
    #[test]
    fn phase_hues_contrast_against_the_casing_colour() {
        for hue in [MapHue::PhaseP, MapHue::PhaseS] {
            let ratio = contrast_ratio(hue.colour(), neutral::CANVAS);
            assert!(ratio >= 4.5, "{hue:?} against casing is {ratio:.2}");
        }
    }

    /// Status colours must be readable on their own washes, since the wash is
    /// what a banner uses as its background.
    #[test]
    fn status_colours_read_on_their_washes() {
        for (name, fg, bg) in [
            ("ok", status::OK, status::OK_DIM),
            ("warn", status::WARN, status::WARN_DIM),
            ("fail", status::FAIL, status::FAIL_DIM),
            ("info", status::INFO, status::INFO_DIM),
        ] {
            let ratio = contrast_ratio(fg, bg);
            assert!(ratio >= 4.5, "{name} is {ratio:.2} on its wash, floor 4.5");
        }
    }

    /// Section 8.5: the disclaimer strip must be unmissable.
    #[test]
    fn the_disclaimer_strip_is_high_contrast() {
        let ratio = contrast_ratio(status::WARN, status::WARN_DIM);
        assert!(ratio >= 7.0, "disclaimer text is {ratio:.2}, floor 7");
    }

    /// Section 9: the focus ring has to be visible wherever focus can land.
    #[test]
    fn the_focus_ring_is_visible_on_every_surface() {
        for surface in [
            neutral::CANVAS,
            neutral::SURFACE_1,
            neutral::SURFACE_2,
            neutral::SURFACE_3,
        ] {
            let ratio = contrast_ratio(neutral::ACCENT, surface);
            assert!(
                ratio >= 3.0,
                "focus ring on {} is {ratio:.2}",
                surface.to_hex()
            );
        }
    }

    /// `text-tertiary` is explicitly never used for information the operator
    /// must read to act, so it is held to a lower floor on purpose. This test
    /// records that intent rather than leaving the weaker value unexplained.
    #[test]
    fn tertiary_text_is_legible_but_deliberately_de_emphasised() {
        let tertiary = contrast_ratio(neutral::TEXT_TERTIARY, neutral::SURFACE_1);
        let secondary = contrast_ratio(neutral::TEXT_SECONDARY, neutral::SURFACE_1);
        assert!(tertiary >= 3.0, "tertiary is {tertiary:.2}, floor 3");
        assert!(
            tertiary < secondary,
            "tertiary must read as quieter than secondary"
        );
    }
}
