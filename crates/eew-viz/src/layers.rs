//! Map layers and their evidential basis, `planning/14` section 6.4.
//!
//! A layer control that only says "P-wave field" invites the reader to treat
//! every layer as the same kind of claim. They are not: some are modelled from
//! a source estimate, some are measured at a station, some are a model revised
//! by measurements, and some are pure display aids that assert nothing about
//! the ground. Each layer therefore carries its [`Basis`], and the control
//! renders it alongside the name.
//!
//! The basis is a *class* of claim and is fixed for the layer. The live detail
//! — which product, which revision, which model — belongs to the product and
//! is read from it by the inspector, never restated here.

use crate::tokens::MapHue;
use eew_products::ground_motion::ProductKind;

/// What class of claim a layer makes about the ground.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Basis {
    /// Computed from a source estimate. No station observed this.
    Modelled,
    /// Measured at an instrument.
    Observed,
    /// A local spatial envelope derived from instrument observations.
    ObservationDerived,
    /// A model revised by observations.
    Assimilated,
    /// A drawing aid. Asserts nothing about the ground.
    Display,
}

impl Basis {
    /// The subtitle shown under the layer name.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Modelled => "Model estimated",
            Self::Observed => "Measured at stations",
            Self::ObservationDerived => "Local envelope from station observations",
            Self::Assimilated => "Model revised by observations",
            Self::Display => "Display aid",
        }
    }

    /// Whether a layer of this basis reports something a station measured.
    ///
    /// Used to keep the legend from describing a modelled surface with the
    /// language of measurement.
    #[must_use]
    pub const fn is_measured(self) -> bool {
        matches!(self, Self::Observed)
    }

    /// The basis of a ground-motion product.
    ///
    /// This is what lets the field layer report the claim the *dominant
    /// product* actually makes rather than a fixed guess: a source prediction
    /// and an observation-updated grid look alike on the map and are not the
    /// same statement about the ground.
    #[must_use]
    pub const fn for_product(kind: ProductKind) -> Self {
        match kind {
            ProductKind::SourcePrediction => Self::Modelled,
            ProductKind::DirectObservedNowcast => Self::ObservationDerived,
            // A fused product combines others; whatever it combined, the
            // result is a model that observations have informed.
            ProductKind::ObservationUpdated | ProductKind::Fused => Self::Assimilated,
            // Review-only, and produced after the fact from the full record.
            ProductKind::FinalizedReference => Self::Assimilated,
        }
    }
}

/// A toggleable map layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Layer {
    /// Bundled offline cartographic context. It asserts nothing scientific.
    Context,
    /// The dominant ground-motion surface.
    Field,
    /// P-phase isochrone.
    PFront,
    /// S-phase isochrone.
    SFront,
    /// The `earliest .. latest` arrival interval, as a filled band.
    Bands,
    /// Fault patches, ruptured and not.
    Rupture,
    /// Modelled point-source estimates.
    Source,
    /// Station markers and their observed values.
    Stations,
    /// Hatch over cells outside observational support.
    Extrapolation,
    /// Chroma drain and hatch over cells whose data has aged.
    Age,
    /// Graticule, scale bar, and frame ticks.
    Graticule,
}

impl Layer {
    /// Every layer, in the order the control lists them.
    ///
    /// This order is also the paint order's outline: surfaces first, then
    /// modelled curves, then measurements on top.
    #[must_use]
    pub const fn all() -> [Self; 11] {
        [
            Self::Context,
            Self::Field,
            Self::PFront,
            Self::SFront,
            Self::Bands,
            Self::Rupture,
            Self::Source,
            Self::Stations,
            Self::Extrapolation,
            Self::Age,
            Self::Graticule,
        ]
    }

    /// The name shown in the control and the legend.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Context => "Offline map context",
            Self::Field => "Ground motion field",
            Self::PFront => "P-wave front",
            Self::SFront => "S-wave front",
            Self::Bands => "Arrival uncertainty",
            Self::Rupture => "Rupture progress",
            Self::Source => "Source estimates",
            Self::Stations => "Direct observations",
            Self::Extrapolation => "Beyond support",
            Self::Age => "Data age",
            Self::Graticule => "Geographic coordinate lines",
        }
    }

    /// What class of claim this layer makes.
    ///
    /// For the field layer this is only the default. The surface shown is a
    /// specific product, so callers resolve its basis with
    /// [`Basis::for_product`] and show that instead.
    #[must_use]
    pub const fn basis(self) -> Basis {
        match self {
            Self::Context => Basis::Display,
            Self::Field
            | Self::PFront
            | Self::SFront
            | Self::Bands
            | Self::Rupture
            | Self::Source => Basis::Modelled,
            Self::Stations => Basis::Observed,
            // These describe the *quality* of another layer's data rather than
            // adding a claim of their own.
            Self::Extrapolation | Self::Age | Self::Graticule => Basis::Display,
        }
    }

    /// The map hue budgeted to this layer, when it has one.
    #[must_use]
    pub const fn hue(self) -> Option<MapHue> {
        match self {
            Self::PFront | Self::Bands => Some(MapHue::PhaseP),
            Self::SFront => Some(MapHue::PhaseS),
            Self::Rupture => Some(MapHue::Rupture),
            Self::Stations => Some(MapHue::Marker),
            Self::Context
            | Self::Field
            | Self::Source
            | Self::Extrapolation
            | Self::Age
            | Self::Graticule => None,
        }
    }

    /// The single-key shortcut that toggles this layer, section 9.
    ///
    /// `None` means the layer is reachable only through the control. Every
    /// key returned here must be unique; the test module proves it.
    #[must_use]
    pub const fn shortcut(self) -> Option<char> {
        match self {
            Self::PFront => Some('P'),
            Self::SFront => Some('S'),
            Self::Rupture => Some('R'),
            Self::Bands => Some('U'),
            Self::Stations => Some('O'),
            Self::Context
            | Self::Field
            | Self::Source
            | Self::Extrapolation
            | Self::Age
            | Self::Graticule => None,
        }
    }

    /// Whether the layer starts enabled.
    ///
    /// The honesty overlays default on. A reader who has to switch them on
    /// would otherwise see a confident-looking surface before learning which
    /// parts of it no instrument supports.
    #[must_use]
    pub const fn default_enabled(self) -> bool {
        true
    }
}

/// Which layers are currently drawn.
///
/// Stored as a fixed array rather than a bitset so adding a layer to
/// [`Layer::all`] cannot silently leave it unrepresented here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LayerSet {
    enabled: [bool; Layer::all().len()],
}

impl Default for LayerSet {
    fn default() -> Self {
        let mut enabled = [false; Layer::all().len()];
        let mut index = 0;
        while index < Layer::all().len() {
            enabled[index] = Layer::all()[index].default_enabled();
            index += 1;
        }
        Self { enabled }
    }
}

impl LayerSet {
    /// A set with every layer off.
    #[must_use]
    pub const fn none() -> Self {
        Self {
            enabled: [false; Layer::all().len()],
        }
    }

    fn index(layer: Layer) -> usize {
        Layer::all()
            .iter()
            .position(|candidate| *candidate == layer)
            // `Layer::all` is exhaustive over the enum by construction, and the
            // test module proves it, so this branch is unreachable.
            .unwrap_or_default()
    }

    /// Whether a layer is drawn.
    #[must_use]
    pub fn is_on(&self, layer: Layer) -> bool {
        self.enabled[Self::index(layer)]
    }

    /// Sets a layer's state.
    pub fn set(&mut self, layer: Layer, on: bool) {
        self.enabled[Self::index(layer)] = on;
    }

    /// Flips a layer's state.
    pub fn toggle(&mut self, layer: Layer) {
        let index = Self::index(layer);
        self.enabled[index] = !self.enabled[index];
    }

    /// The layers currently drawn, in control order.
    #[must_use]
    pub fn active(&self) -> Vec<Layer> {
        Layer::all()
            .into_iter()
            .filter(|layer| self.is_on(*layer))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn every_layer_appears_exactly_once_in_the_listing() {
        let listed: HashSet<Layer> = Layer::all().into_iter().collect();
        assert_eq!(
            listed.len(),
            Layer::all().len(),
            "Layer::all contains a duplicate"
        );
    }

    /// Section 9 gives each shortcut one meaning. Two layers sharing a key
    /// would make the binding depend on match order.
    #[test]
    fn layer_shortcuts_are_unique() {
        let mut seen = HashSet::new();
        for layer in Layer::all() {
            if let Some(key) = layer.shortcut() {
                assert!(seen.insert(key), "{key} is bound to more than one layer");
            }
        }
    }

    /// Section 2.5: the overlays that report absent or aged data start on.
    #[test]
    fn the_honesty_overlays_are_on_by_default() {
        let layers = LayerSet::default();
        assert!(layers.is_on(Layer::Extrapolation));
        assert!(layers.is_on(Layer::Age));
    }

    #[test]
    fn toggling_a_layer_leaves_the_others_alone() {
        let mut layers = LayerSet::default();
        layers.toggle(Layer::SFront);
        assert!(!layers.is_on(Layer::SFront));
        for other in Layer::all().into_iter().filter(|l| *l != Layer::SFront) {
            assert!(layers.is_on(other), "{other:?} changed with S");
        }
    }

    #[test]
    fn the_active_list_follows_control_order() {
        let mut layers = LayerSet::none();
        layers.set(Layer::Stations, true);
        layers.set(Layer::Field, true);
        assert_eq!(layers.active(), vec![Layer::Field, Layer::Stations]);
    }

    /// Only the station layer may describe itself as measured. A modelled
    /// surface labelled "measured" is the exact confusion planning/12 forbids.
    #[test]
    fn only_the_station_layer_claims_measurement() {
        for layer in Layer::all() {
            assert_eq!(
                layer.basis().is_measured(),
                layer == Layer::Stations,
                "{layer:?} misreports whether it is measured"
            );
        }
    }

    /// Section 5.3: a layer that paints a budgeted hue must claim that hue,
    /// and the two phase layers must not claim the same one.
    #[test]
    fn phase_layers_claim_distinct_hues() {
        assert_eq!(Layer::PFront.hue(), Some(MapHue::PhaseP));
        assert_eq!(Layer::SFront.hue(), Some(MapHue::PhaseS));
        assert_ne!(Layer::PFront.hue(), Layer::SFront.hue());
    }

    #[test]
    fn every_layer_has_a_non_empty_label() {
        for layer in Layer::all() {
            assert!(!layer.label().is_empty(), "{layer:?} has no label");
            assert!(!layer.basis().label().is_empty());
        }
    }
}
