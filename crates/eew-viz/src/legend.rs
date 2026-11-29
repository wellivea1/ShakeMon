//! The generated legend, `planning/14` section 6.4.
//!
//! A legend maintained by hand is a second description of the map, and two
//! descriptions drift. This one is *computed* from the same constants the
//! renderer paints with: the ramp stops come from [`ramp::field_colour`], the
//! phase strokes from [`contours::phase_colour`] and [`contours::phase_dash`],
//! the hatch pitches and opacities from the `fields` constants, the intensity steps from
//! [`ramp::mmi_legend`]. Change a painted value and the legend follows in the
//! same commit, because there is nowhere else for it to be written down.
//!
//! The legend also only describes layers that are currently drawn. A key for
//! something the reader cannot see on the map is a claim about a picture that
//! is not in front of them.

use crate::{
    color::Rgb,
    contours, fields,
    layers::{Basis, Layer, LayerSet},
    marks, ramp,
    ramp::Measure,
    tokens::{casing, context as context_tokens, neutral},
};
use eew_products::{arrival::Phase, ground_motion::ProductKind};

/// Number of colour stops sampled from a continuous ramp.
///
/// Enough to read as continuous at legend width; few enough that the caller
/// can draw them as discrete rectangles without an image.
pub const RAMP_STOPS: usize = 32;

/// A drawable key mark.
///
/// Each variant carries the geometry the renderer uses, not a picture, so a
/// backend draws the key with the same primitives it draws the map with.
#[derive(Clone, Debug, PartialEq)]
pub enum Swatch {
    /// A modelled point-source star, distinct from a private site diamond.
    SourcePoint,
    /// A continuous ramp, sampled low to high.
    Ramp {
        /// Colour stops, ordered from the low end of the domain.
        stops: Vec<Rgb>,
    },
    /// A solid block of colour at full opacity.
    Fill {
        /// The block's colour.
        colour: Rgb,
    },
    /// A block of colour at partial opacity over the canvas.
    Wash {
        /// The wash's colour.
        colour: Rgb,
        /// Opacity, matching the painted value.
        alpha: f32,
    },
    /// A stroked line, optionally dashed and optionally cased.
    Line {
        /// Stroke colour.
        colour: Rgb,
        /// Dash pattern, if the stroke is dashed.
        dash: Option<[f32; 2]>,
        /// Whether the stroke is drawn over a dark under-stroke.
        cased: bool,
        /// Stroke width in pixels.
        width: f32,
    },
    /// Diagonal hatching.
    Hatch {
        /// Line colour.
        colour: Rgb,
        /// Whether the lines rise left to right.
        rising: bool,
        /// Spacing between lines, in pixels.
        pitch: f32,
        /// Opacity, matching the painted value.
        alpha: f32,
    },
    /// A filled circle, as a station marker is drawn.
    Disc {
        /// Fill colour.
        colour: Rgb,
        /// Radius in pixels.
        radius: f32,
    },
    /// A square patch, as a fault patch is drawn.
    Patch {
        /// Patch colour.
        colour: Rgb,
        /// Opacity, matching the painted value.
        alpha: f32,
        /// Half-width in pixels.
        half: f32,
    },
}

/// One row of a legend section.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    /// The mark drawn in the key column.
    pub swatch: Swatch,
    /// What the mark means.
    pub label: String,
    /// A qualifier shown in de-emphasised text, when one is needed.
    pub note: Option<String>,
}

impl Entry {
    fn new(swatch: Swatch, label: impl Into<String>) -> Self {
        Self {
            swatch,
            label: label.into(),
            note: None,
        }
    }

    fn with_note(mut self, note: impl Into<String>) -> Self {
        self.note = Some(note.into());
        self
    }
}

/// A titled group of entries, corresponding to one drawn layer.
#[derive(Clone, Debug, PartialEq)]
pub struct Section {
    /// The layer this section describes.
    pub layer: Layer,
    /// Section heading.
    pub title: String,
    /// What class of claim the layer makes.
    pub basis: Basis,
    /// The keys.
    pub entries: Vec<Entry>,
    /// Domain endpoints and units, when the section describes a scale.
    pub domain: Option<Domain>,
}

/// The fixed display domain of a continuous scale, section 5.4.
#[derive(Clone, Debug, PartialEq)]
pub struct Domain {
    /// Low endpoint, in `units`.
    pub low: f64,
    /// High endpoint, in `units`.
    pub high: f64,
    /// Units of both endpoints.
    pub units: &'static str,
    /// Whether the scale is logarithmic.
    pub logarithmic: bool,
}

/// The whole legend.
#[derive(Clone, Debug, PartialEq)]
pub struct Legend {
    /// Sections, in layer order.
    pub sections: Vec<Section>,
}

/// What the field layer is currently painting.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Surface {
    /// A continuous physical measure on the fixed logarithmic ramp.
    Field(Measure),
    /// Stepped ordinal intensity.
    Intensity,
}

/// Builds the legend for the current map state.
///
/// Only enabled layers contribute. The field section describes whichever
/// surface is dominant, and names the product kind's basis rather than a
/// generic "shaking", so a modelled surface is never described in the language
/// of measurement.
#[must_use]
pub fn legend(surface: Surface, dominant: ProductKind, layers: &LayerSet) -> Legend {
    map_legend(surface, Some(dominant), layers)
}

/// Key for enabled map layers when the selected measure has no published grid.
#[must_use]
pub fn map_legend(surface: Surface, field: Option<ProductKind>, layers: &LayerSet) -> Legend {
    let mut sections = Vec::new();
    for layer in layers.active() {
        let entries = entries_for(layer, surface, field);
        if entries.is_empty() {
            continue;
        }
        let basis = if layer == Layer::Field {
            let Some(kind) = field else { continue };
            Basis::for_product(kind)
        } else {
            layer.basis()
        };
        sections.push(Section {
            layer,
            title: layer.label().to_owned(),
            basis,
            entries,
            domain: domain_for(layer, surface),
        });
    }
    Legend { sections }
}

fn domain_for(layer: Layer, surface: Surface) -> Option<Domain> {
    if layer != Layer::Field {
        return None;
    }
    match surface {
        Surface::Field(measure) => {
            let (low, high) = measure.domain();
            Some(Domain {
                low,
                high,
                units: measure.units(),
                logarithmic: true,
            })
        }
        // Intensity is ordinal: it has classes, not endpoints on a scale.
        Surface::Intensity => None,
    }
}

fn entries_for(layer: Layer, surface: Surface, dominant: Option<ProductKind>) -> Vec<Entry> {
    match layer {
        Layer::Source => vec![
            Entry::new(Swatch::SourcePoint, "Modelled source point")
                .with_note("no calibrated location coverage"),
        ],
        Layer::Context => vec![
            Entry::new(
                Swatch::Fill {
                    colour: context_tokens::WATER,
                },
                "Ocean and inland water",
            )
            .with_note("Natural Earth-derived display context"),
            Entry::new(
                Swatch::Fill {
                    colour: context_tokens::LAND,
                },
                "Land",
            )
            .with_note("schematic 1:110m context"),
            Entry::new(
                Swatch::Line {
                    colour: context_tokens::COASTLINE,
                    dash: None,
                    cased: false,
                    width: 1.0,
                },
                "Coastline",
            ),
            Entry::new(
                Swatch::Line {
                    colour: context_tokens::BOUNDARY,
                    dash: Some([6.0, 4.0]),
                    cased: false,
                    width: 1.0,
                },
                "Administrative boundaries",
            )
            .with_note("solid/dashed/dotted/dash-dot preserve source class; not official"),
            Entry::new(
                Swatch::Fill {
                    colour: context_tokens::LABEL,
                },
                "Bounded place labels",
            )
            .with_note("yield to scientific and site marks"),
        ],
        Layer::Field => dominant.map_or_else(Vec::new, |kind| field_entries(surface, kind)),
        Layer::PFront => vec![phase_entry(Phase::P)],
        Layer::SFront => vec![phase_entry(Phase::S)],
        Layer::Bands => vec![
            Entry::new(
                Swatch::Wash {
                    colour: contours::phase_colour(Phase::P),
                    alpha: contours::BAND_ALPHA,
                },
                "P may have arrived",
            )
            .with_note("earliest \u{2264} now \u{2264} latest"),
            Entry::new(
                Swatch::Wash {
                    colour: contours::phase_colour(Phase::S),
                    alpha: contours::BAND_ALPHA,
                },
                "S may have arrived",
            )
            .with_note("earliest \u{2264} now \u{2264} latest"),
        ],
        Layer::Rupture => vec![
            Entry::new(
                Swatch::Patch {
                    colour: crate::tokens::map::RUPTURE,
                    alpha: marks::PATCH_RUPTURED_ALPHA,
                    half: marks::PATCH_HALF_PX,
                },
                "Ruptured",
            ),
            Entry::new(
                Swatch::Patch {
                    colour: crate::tokens::map::RUPTURE,
                    alpha: marks::PATCH_UNRUPTURED_ALPHA,
                    half: marks::PATCH_HALF_PX,
                },
                "Not yet reached",
            )
            .with_note("same geometry, lower opacity"),
        ],
        Layer::Stations => station_entries(surface),
        Layer::Extrapolation => vec![
            Entry::new(
                Swatch::Hatch {
                    colour: neutral::TEXT_PRIMARY,
                    rising: true,
                    pitch: fields::EXTRAPOLATION_PITCH,
                    alpha: fields::EXTRAPOLATION_ALPHA,
                },
                "Beyond observational support",
            )
            .with_note("value is extrapolated"),
        ],
        Layer::Age => vec![
            Entry::new(
                Swatch::Hatch {
                    colour: neutral::TEXT_PRIMARY,
                    rising: false,
                    pitch: fields::STALENESS_PITCH,
                    alpha: fields::STALENESS_ALPHA,
                },
                "Stale",
            )
            .with_note("chroma also drained"),
        ],
        // The graticule is geometry the reader can already interpret from its
        // own labels; a key for it would only restate them.
        Layer::Graticule => Vec::new(),
    }
}

fn field_entries(surface: Surface, dominant: ProductKind) -> Vec<Entry> {
    match surface {
        Surface::Field(measure) => {
            let mut entries = vec![
                Entry::new(
                    Swatch::Ramp {
                        stops: ramp_stops(),
                    },
                    format!("{} ({})", measure_name(measure), measure.units()),
                )
                .with_note(format!("{} \u{b7} fixed log domain", dominant.label())),
            ];
            entries.push(unpainted_entry());
            entries
        }
        Surface::Intensity => {
            let mut entries: Vec<Entry> = ramp::mmi_legend()
                .into_iter()
                .map(|(label, colour)| Entry::new(Swatch::Fill { colour }, label))
                .collect();
            entries.push(unpainted_entry());
            entries
        }
    }
}

/// The key for a cell the product declines to report.
///
/// Section 2.5: absence is not zero. The cell is left at canvas, so the legend
/// has to name the canvas itself as a meaningful state — otherwise an
/// unpainted region reads as the bottom of the scale.
fn unpainted_entry() -> Entry {
    Entry::new(
        Swatch::Fill {
            colour: neutral::CANVAS,
        },
        "No value",
    )
    .with_note("unpainted \u{2014} not zero")
}

fn station_entries(surface: Surface) -> Vec<Entry> {
    let shares_scale = matches!(surface, Surface::Field(_));
    let mut entries = vec![Entry::new(
        Swatch::Disc {
            colour: ramp::field_colour(0.62),
            radius: marks::STATION_RADIUS_PX,
        },
        "Station observation",
    )];
    entries.push(if shares_scale {
        Entry::new(
            Swatch::Disc {
                colour: ramp::field_colour(0.62),
                radius: marks::STATION_RADIUS_PX,
            },
            "Filled on the field scale",
        )
        .with_note("directly comparable with the surface")
    } else {
        Entry::new(
            Swatch::Disc {
                colour: neutral::SURFACE_3,
                radius: marks::STATION_RADIUS_PX,
            },
            "Neutral fill",
        )
        .with_note("measure differs from the surface")
    });
    entries
}

/// Key mark for the arrival-time contour on the map.
pub fn phase_swatch(phase: Phase) -> Swatch {
    Swatch::Line {
        colour: contours::phase_colour(phase),
        dash: contours::phase_dash(phase),
        cased: true,
        width: casing::STROKE_PX,
    }
}

fn phase_entry(phase: Phase) -> Entry {
    Entry::new(
        phase_swatch(phase),
        format!("{} front at the replay clock", phase.label().to_uppercase()),
    )
    .with_note(match phase {
        Phase::P => "solid".to_owned(),
        Phase::S => "dashed \u{2014} distinct without colour".to_owned(),
    })
}

const fn measure_name(measure: Measure) -> &'static str {
    match measure {
        Measure::Pga => "Peak ground acceleration",
        Measure::Pgv => "Peak ground velocity",
    }
}

/// Samples the continuous ramp at even positions across its domain.
fn ramp_stops() -> Vec<Rgb> {
    (0..RAMP_STOPS)
        .map(|step| {
            let denominator = f64::from(u32::try_from(RAMP_STOPS - 1).unwrap_or(1));
            ramp::field_colour(f64::from(u32::try_from(step).unwrap_or(0)) / denominator)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::lightness;

    fn full() -> Legend {
        legend(
            Surface::Field(Measure::Pga),
            ProductKind::SourcePrediction,
            &LayerSet::default(),
        )
    }

    /// The anti-drift property: every colour the legend shows for the ramp is
    /// the colour the renderer would paint at that position.
    #[test]
    fn ramp_stops_are_the_painted_colours() {
        let stops = ramp_stops();
        assert_eq!(stops.len(), RAMP_STOPS);
        for (step, stop) in stops.iter().enumerate() {
            let denominator = f64::from(u32::try_from(RAMP_STOPS - 1).unwrap_or(1));
            let position = f64::from(u32::try_from(step).unwrap_or(0)) / denominator;
            assert_eq!(*stop, ramp::field_colour(position));
        }
    }

    /// Section 5.4: the ramp must read as an ordered scale in grayscale, so
    /// its sampled lightness has to increase monotonically.
    #[test]
    fn the_sampled_ramp_stays_monotonic_in_lightness() {
        for pair in ramp_stops().windows(2) {
            assert!(
                lightness(pair[1]) > lightness(pair[0]),
                "{} is not lighter than {}",
                pair[1].to_hex(),
                pair[0].to_hex()
            );
        }
    }

    /// A key for something not drawn describes a picture the reader is not
    /// looking at.
    #[test]
    fn disabled_layers_contribute_no_section() {
        let mut layers = LayerSet::default();
        layers.set(Layer::SFront, false);
        layers.set(Layer::Rupture, false);
        let legend = legend(
            Surface::Field(Measure::Pga),
            ProductKind::SourcePrediction,
            &layers,
        );
        assert!(!legend.sections.iter().any(|s| s.layer == Layer::SFront));
        assert!(!legend.sections.iter().any(|s| s.layer == Layer::Rupture));
        assert!(legend.sections.iter().any(|s| s.layer == Layer::PFront));
    }

    #[test]
    fn an_empty_layer_set_yields_an_empty_legend() {
        let legend = legend(
            Surface::Field(Measure::Pga),
            ProductKind::SourcePrediction,
            &LayerSet::none(),
        );
        assert!(legend.sections.is_empty());
    }

    /// Section 6.1: the phases are distinguishable without colour, so the
    /// legend must show the dash that carries that distinction.
    #[test]
    fn the_phase_keys_differ_by_dash_not_only_hue() {
        let legend = full();
        let stroke = |layer: Layer| {
            legend
                .sections
                .iter()
                .find(|section| section.layer == layer)
                .and_then(|section| section.entries.first())
                .map(|entry| entry.swatch.clone())
        };
        let p = stroke(Layer::PFront).expect("the P section carries a swatch");
        let s = stroke(Layer::SFront).expect("the S section carries a swatch");
        assert!(
            matches!(p, Swatch::Line { dash: None, .. }),
            "P must be solid, got {p:?}"
        );
        assert!(
            matches!(s, Swatch::Line { dash: Some(dash), .. } if dash == casing::S_DASH_PX),
            "S must carry the painted dash, got {s:?}"
        );
    }

    /// Section 5.4: the domain is fixed and stated. Auto-scaling is prohibited,
    /// so the legend must be able to state endpoints that never move.
    #[test]
    fn the_field_section_states_the_fixed_domain() {
        for measure in [Measure::Pga, Measure::Pgv] {
            let legend = legend(
                Surface::Field(measure),
                ProductKind::SourcePrediction,
                &LayerSet::default(),
            );
            let field = legend
                .sections
                .iter()
                .find(|section| section.layer == Layer::Field)
                .expect("the field layer is enabled");
            let domain = field.domain.clone().expect("a measure has a domain");
            assert_eq!((domain.low, domain.high), measure.domain());
            assert_eq!(domain.units, measure.units());
            assert!(domain.logarithmic);
        }
    }

    /// Section 2.5. The unpainted state is the one a reader is most likely to
    /// misread as "zero", so it is the one the legend must always name.
    #[test]
    fn every_surface_names_the_unpainted_state() {
        for surface in [
            Surface::Field(Measure::Pga),
            Surface::Field(Measure::Pgv),
            Surface::Intensity,
        ] {
            let legend = legend(surface, ProductKind::SourcePrediction, &LayerSet::default());
            let field = legend
                .sections
                .iter()
                .find(|section| section.layer == Layer::Field)
                .expect("the field layer is enabled");
            let last = field.entries.last().expect("entries exist");
            assert_eq!(last.label, "No value");
            assert_eq!(
                last.swatch,
                Swatch::Fill {
                    colour: neutral::CANVAS
                },
                "the no-value key must be the canvas the map leaves showing"
            );
        }
    }

    /// The field section reports the dominant product's basis, so switching
    /// from a prediction to an assimilated grid changes what the legend claims.
    #[test]
    fn the_field_section_reports_the_dominant_products_basis() {
        for (kind, expected) in [
            (ProductKind::SourcePrediction, Basis::Modelled),
            (
                ProductKind::DirectObservedNowcast,
                Basis::ObservationDerived,
            ),
            (ProductKind::ObservationUpdated, Basis::Assimilated),
        ] {
            let legend = legend(Surface::Field(Measure::Pga), kind, &LayerSet::default());
            let field = legend
                .sections
                .iter()
                .find(|section| section.layer == Layer::Field)
                .expect("the field layer is enabled");
            assert_eq!(field.basis, expected, "{kind:?}");
        }
    }

    /// Section 6.3: a station may only share the field's colour scale when it
    /// reports the same measure. Otherwise the fill would invite a comparison
    /// between different quantities.
    #[test]
    fn stations_only_share_the_scale_when_the_surface_is_one() {
        let intensity = legend(
            Surface::Intensity,
            ProductKind::SourcePrediction,
            &LayerSet::default(),
        );
        let section = intensity
            .sections
            .iter()
            .find(|section| section.layer == Layer::Stations)
            .expect("stations are enabled");
        assert!(
            section
                .entries
                .iter()
                .any(|entry| entry.label == "Neutral fill"),
            "an intensity surface must not lend its scale to a PGA marker"
        );
    }

    /// Section 5.6: the two hatch families must differ in direction and pitch,
    /// or a cell carrying both reads as one denser pattern.
    #[test]
    fn the_hatch_keys_carry_the_painted_pitches_and_differ() {
        let legend = full();
        let hatch = |layer: Layer| {
            legend
                .sections
                .iter()
                .find(|section| section.layer == layer)
                .and_then(|section| section.entries.first())
                .map(|entry| entry.swatch.clone())
        };
        let extrapolation = hatch(Layer::Extrapolation).expect("the section exists");
        let stale = hatch(Layer::Age).expect("the section exists");
        let read = |swatch: &Swatch| match *swatch {
            Swatch::Hatch {
                rising,
                pitch,
                alpha,
                ..
            } => Some((rising, pitch, alpha)),
            _ => None,
        };
        let (extrapolation_rising, extrapolation_pitch, extrapolation_alpha) =
            read(&extrapolation).expect("the beyond-support key is hatched");
        let (stale_rising, stale_pitch, _) = read(&stale).expect("the stale key is hatched");
        assert!((extrapolation_pitch - fields::EXTRAPOLATION_PITCH).abs() < f32::EPSILON);
        assert!((extrapolation_alpha - fields::EXTRAPOLATION_ALPHA).abs() < f32::EPSILON);
        assert!((stale_pitch - fields::STALENESS_PITCH).abs() < f32::EPSILON);
        assert_ne!(
            extrapolation_rising, stale_rising,
            "the families must run in opposite directions"
        );
        assert!(
            (extrapolation_pitch - stale_pitch).abs() > f32::EPSILON,
            "the families must not share a pitch"
        );
    }

    #[test]
    fn sections_follow_layer_order() {
        let legend = full();
        let order: Vec<Layer> = legend
            .sections
            .iter()
            .map(|section| section.layer)
            .collect();
        let mut expected: Vec<Layer> = Layer::all()
            .into_iter()
            .filter(|layer| *layer != Layer::Graticule)
            .collect();
        expected.retain(|layer| order.contains(layer));
        assert_eq!(order, expected);
    }

    #[test]
    fn every_entry_is_labelled() {
        for surface in [Surface::Field(Measure::Pgv), Surface::Intensity] {
            for section in legend(surface, ProductKind::Fused, &LayerSet::default()).sections {
                assert!(!section.title.is_empty());
                for entry in section.entries {
                    assert!(
                        !entry.label.is_empty(),
                        "unlabelled key in {}",
                        section.title
                    );
                }
            }
        }
    }
}
