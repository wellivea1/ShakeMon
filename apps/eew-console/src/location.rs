//! "Your location" for Map + alert: local-only place search, an explicit map
//! pick and typed coordinates (planning doc 16 §9).
//!
//! Place search reads the bundled Natural Earth populated places and the
//! bundled South Bay names already drawn on the map. Nothing here makes a
//! network request; the only command is the explicit site save to the local
//! daemon's private registry. A chosen place is a city or neighbourhood point,
//! so its declared uncertainty says so.

use eew_protocol::{
    LocationSource, MonitoredSite, MonitoredSiteDraft, ProtocolTimestamp, SitePersistencePolicy,
    SitePrivacyPolicy,
};
use egui::{RichText, Ui};
use serde::Deserialize;

use crate::theme;

/// A Natural Earth populated place is one point for a whole town or city.
const WORLD_PLACE_UNCERTAINTY_METRES: f64 = 5_000.0;
/// A bundled neighbourhood or landmark name covers a smaller area.
const LOCAL_NAME_UNCERTAINTY_METRES: f64 = 1_000.0;
const TYPED_UNCERTAINTY_METRES: f64 = 100.0;
const MIN_MAP_PICK_UNCERTAINTY_METRES: f64 = 50.0;
const MAX_RESULTS: usize = 6;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Place {
    pub(crate) name: String,
    pub(crate) latitude: f64,
    pub(crate) longitude: f64,
    rank: u8,
    local: bool,
    folded: String,
}

/// Bounded offline gazetteer built once from the bundled map context.
pub(crate) struct Gazetteer {
    places: Vec<Place>,
}

#[derive(Deserialize)]
struct LocalContext {
    labels: Vec<LocalLabel>,
}

#[derive(Deserialize)]
struct LocalLabel {
    name: String,
    lon: f64,
    lat: f64,
    rank: u8,
    #[serde(rename = "type")]
    kind: String,
}

impl Gazetteer {
    pub(crate) fn bundled() -> Result<Self, String> {
        let world: Vec<(u8, String, f64, f64)> = serde_json::from_slice(include_bytes!(
            "../../../assets/map-context/operator/places.json"
        ))
        .map_err(|error| error.to_string())?;
        let local: LocalContext = serde_json::from_slice(include_bytes!(
            "../../../assets/map-context/operator/south-bay.json"
        ))
        .map_err(|error| error.to_string())?;
        let mut places: Vec<Place> = local
            .labels
            .into_iter()
            .filter(|label| label.kind != "water")
            .map(|label| Place::new(label.name, label.lat, label.lon, label.rank, true))
            .collect();
        places.extend(
            world
                .into_iter()
                .map(|(rank, name, lon, lat)| Place::new(name, lat, lon, rank, false)),
        );
        places.retain(|place| {
            !place.folded.is_empty()
                && place.latitude.is_finite()
                && place.longitude.is_finite()
                && (-90.0..=90.0).contains(&place.latitude)
                && (-180.0..=180.0).contains(&place.longitude)
        });
        Ok(Self { places })
    }

    #[cfg(test)]
    fn from_places(places: Vec<Place>) -> Self {
        Self { places }
    }

    /// Names whose start, or the start of any word, matches the query.
    /// Places inside the current region come first, then whole-name
    /// prefixes, larger places and shorter names.
    pub(crate) fn search(&self, query: &str, extent: Option<[f64; 4]>) -> Vec<&Place> {
        let query = fold(query);
        if query.chars().count() < 2 {
            return Vec::new();
        }
        let mut matches: Vec<(bool, bool, u8, usize, &Place)> = self
            .places
            .iter()
            .filter_map(|place| {
                let whole = place.folded.starts_with(&query);
                let word = whole
                    || place
                        .folded
                        .match_indices(&query)
                        .any(|(at, _)| place.folded[..at].ends_with(' '));
                word.then(|| {
                    let inside = place.inside(extent);
                    (!inside, !whole, place.rank, place.name.len(), place)
                })
            })
            .collect();
        matches.sort_by(|a, b| {
            (a.0, a.1, a.2, a.3)
                .cmp(&(b.0, b.1, b.2, b.3))
                .then_with(|| a.4.name.cmp(&b.4.name))
        });
        // The bundled local and world name lists can both hold one town;
        // keep the first of the same name within 10 km.
        let mut kept: Vec<&Place> = Vec::new();
        for (.., place) in matches {
            if kept.len() == MAX_RESULTS {
                break;
            }
            if !kept
                .iter()
                .any(|other| other.folded == place.folded && other.near(place, 10_000.0))
            {
                kept.push(place);
            }
        }
        kept
    }
}

impl Place {
    pub(crate) fn inside(&self, extent: Option<[f64; 4]>) -> bool {
        extent.is_some_and(|bounds| {
            eew_core::station_coverage::extent_contains(bounds, self.longitude, self.latitude)
        })
    }

    /// Equirectangular distance test, adequate for de-duplicating names.
    fn near(&self, other: &Self, metres: f64) -> bool {
        let mean = ((self.latitude + other.latitude) / 2.0).to_radians();
        let dx = (self.longitude - other.longitude).to_radians() * mean.cos();
        let dy = (self.latitude - other.latitude).to_radians();
        6_371_000.0 * dx.hypot(dy) <= metres
    }

    fn new(name: String, latitude: f64, longitude: f64, rank: u8, local: bool) -> Self {
        let folded = fold(&name);
        Self {
            name,
            latitude,
            longitude,
            rank,
            local,
            folded,
        }
    }
}

/// Lowercase, Latin diacritics removed, punctuation as spaces, single spaces.
fn fold(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars().flat_map(char::to_lowercase) {
        let mapped: &str = match c {
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' => "a",
            'æ' => "ae",
            'ç' | 'ć' | 'č' => "c",
            'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ė' | 'ę' => "e",
            'ì' | 'í' | 'î' | 'ï' | 'ī' => "i",
            'ñ' | 'ń' => "n",
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' => "o",
            'œ' => "oe",
            'ß' => "ss",
            'ù' | 'ú' | 'û' | 'ü' | 'ū' => "u",
            'ý' | 'ÿ' => "y",
            'ž' | 'ź' | 'ż' => "z",
            'š' | 'ś' => "s",
            '-' | '\'' | '’' | '.' | ',' | '/' | '(' | ')' => " ",
            c if c.is_whitespace() => " ",
            c => {
                out.push(c);
                continue;
            }
        };
        out.push_str(mapped);
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Parses one coordinate in decimal degrees, accepting a hemisphere letter.
fn parse_degrees(text: &str, positive: char, negative: char, limit: f64) -> Result<f64, String> {
    let trimmed = text.trim().trim_end_matches('°').trim();
    let (number, sign) = match trimmed.chars().last().map(|c| c.to_ascii_uppercase()) {
        Some(letter) if letter == positive => (&trimmed[..trimmed.len() - 1], 1.0),
        Some(letter) if letter == negative => (&trimmed[..trimmed.len() - 1], -1.0),
        _ => (trimmed, 1.0),
    };
    let value: f64 = number
        .trim()
        .trim_end_matches('°')
        .trim()
        .parse()
        .map_err(|_| "Enter decimal degrees, for example 34.05 and -118.24.".to_owned())?;
    let value = value * sign;
    if !value.is_finite() || value.abs() > limit {
        return Err(format!(
            "Values must lie between -{limit} and {limit} degrees."
        ));
    }
    Ok(value)
}

/// A chosen location before it is saved.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Candidate {
    pub(crate) label: String,
    pub(crate) latitude: f64,
    pub(crate) longitude: f64,
    pub(crate) uncertainty_metres: f64,
    pub(crate) source: LocationSource,
}

impl Candidate {
    fn from_place(place: &Place) -> Self {
        Self {
            label: place.name.clone(),
            latitude: place.latitude,
            longitude: place.longitude,
            uncertainty_metres: if place.local {
                LOCAL_NAME_UNCERTAINTY_METRES
            } else {
                WORLD_PLACE_UNCERTAINTY_METRES
            },
            // A place chosen from the bundled list is a deliberate manual
            // choice of known coordinates. The GIS-2 command boundary admits
            // only manual and map-click input, so no geocoder provenance is
            // claimed; the label names the place and the radius its extent.
            source: LocationSource::Manual,
        }
    }

    /// The complete private draft sent to the local daemon.
    pub(crate) fn draft(
        &self,
        acquired_utc: ProtocolTimestamp,
        persistence: SitePersistencePolicy,
    ) -> MonitoredSiteDraft {
        MonitoredSiteDraft {
            label: self.label.trim().chars().take(64).collect(),
            latitude_degrees: self.latitude,
            longitude_degrees: self.longitude,
            elevation_metres: None,
            horizontal_uncertainty_metres: self.uncertainty_metres,
            location_source: self.source,
            location_provider: None,
            acquired_utc,
            persistence,
            privacy: SitePrivacyPolicy::PrivateLocalExact,
            active: true,
            local_decision_profile_id: None,
        }
    }

    pub(crate) fn describe(&self) -> String {
        format!(
            "{} · {} · {}",
            self.label,
            format_position(self.latitude, self.longitude),
            precision_text(self.uncertainty_metres)
        )
    }
}

pub(crate) fn format_position(latitude: f64, longitude: f64) -> String {
    format!(
        "{:.2}°{} {:.2}°{}",
        latitude.abs(),
        if latitude >= 0.0 { 'N' } else { 'S' },
        longitude.abs(),
        if longitude >= 0.0 { 'E' } else { 'W' }
    )
}

pub(crate) fn precision_text(metres: f64) -> String {
    if metres >= 1_000.0 {
        format!("within about {:.0} km", metres / 1_000.0)
    } else {
        format!("within about {:.0} m", metres.max(1.0))
    }
}

/// What the picker asks the console to do.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Action {
    Save(Candidate),
    Remove,
    Close,
}

#[derive(Default)]
pub(crate) struct Picker {
    results_page: usize,
    open: bool,
    query: String,
    candidate: Option<Candidate>,
    map_armed: bool,
    latitude: String,
    longitude: String,
    typed_error: Option<String>,
    save_error: Option<String>,
    focus_query: bool,
}

impl Picker {
    pub(crate) fn open(&mut self) {
        *self = Self {
            open: true,
            focus_query: true,
            ..Self::default()
        };
    }

    pub(crate) const fn is_open(&self) -> bool {
        self.open
    }

    pub(crate) const fn map_armed(&self) -> bool {
        self.open && self.map_armed
    }

    pub(crate) fn close(&mut self) {
        *self = Self::default();
    }

    /// Shows why a draft could not be sent.
    pub(crate) fn refuse(&mut self, reason: String) {
        self.save_error = Some(reason);
    }

    /// Takes one armed map click. The uncertainty follows the map scale so a
    /// zoomed-out click does not claim street precision.
    pub(crate) fn accept_map_pick(
        &mut self,
        latitude: f64,
        longitude: f64,
        metres_per_point: f64,
    ) -> bool {
        if !self.map_armed() || !latitude.is_finite() || !longitude.is_finite() {
            return false;
        }
        self.map_armed = false;
        let uncertainty = (metres_per_point * 8.0).clamp(
            MIN_MAP_PICK_UNCERTAINTY_METRES,
            eew_protocol::MAX_HORIZONTAL_UNCERTAINTY_METRES,
        );
        self.candidate = Some(Candidate {
            label: "My location".to_owned(),
            latitude,
            longitude,
            uncertainty_metres: if uncertainty.is_finite() {
                uncertainty
            } else {
                MIN_MAP_PICK_UNCERTAINTY_METRES
            },
            source: LocationSource::MapClick,
        });
        true
    }

    fn use_typed(&mut self) {
        let parsed = parse_degrees(&self.latitude, 'N', 'S', 90.0).and_then(|latitude| {
            parse_degrees(&self.longitude, 'E', 'W', 180.0).map(|longitude| (latitude, longitude))
        });
        match parsed {
            Ok((latitude, longitude)) => {
                self.typed_error = None;
                self.candidate = Some(Candidate {
                    label: "My location".to_owned(),
                    latitude,
                    longitude,
                    uncertainty_metres: TYPED_UNCERTAINTY_METRES,
                    source: LocationSource::Manual,
                });
            }
            Err(error) => self.typed_error = Some(error),
        }
    }

    /// Draws the sheet body. `status` is the latest local save outcome.
    pub(crate) fn show(
        &mut self,
        ui: &mut Ui,
        gazetteer: Result<&Gazetteer, &str>,
        extent: Option<[f64; 4]>,
        current: Option<&MonitoredSite>,
        status: Option<(&str, bool)>,
        busy: bool,
    ) -> Option<Action> {
        let mut action = None;
        ui.horizontal(|ui| {
            ui.heading("Your location");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button("Close").clicked() {
                    action = Some(Action::Close);
                }
            });
        });
        if let Some(site) = current {
            ui.add(
                egui::Label::new(format!(
                    "Saved · {} · {}",
                    site.label,
                    format_position(site.latitude_degrees, site.longitude_degrees)
                ))
                .truncate(),
            );
        }
        let method = theme::tabs(
            ui,
            "location entry method",
            &["Town or city", "Coordinates", "Pick on map"],
        );
        if method != 2 {
            self.map_armed = false;
        }
        if method == 0 {
            let label = ui.strong("Town or city");
            let search = ui.add(
                egui::TextEdit::singleline(&mut self.query)
                    .hint_text("Pasadena or Lyon")
                    .desired_width(f32::INFINITY),
            );
            let search = search.labelled_by(label.id);
            if search.changed() {
                self.results_page = 0;
            }
            if self.focus_query {
                search.request_focus();
                self.focus_query = false;
            }
            match gazetteer {
                Ok(gazetteer) => {
                    let results = gazetteer.search(&self.query, extent);
                    if results.is_empty() && fold(&self.query).chars().count() >= 2 {
                        ui.weak(
                            "No matching place. Choose a point on the map or enter coordinates.",
                        );
                    }
                    let count = results.len();
                    let rows = if ui.available_height() < 165. {
                        2
                    } else if ui.available_height() < 245. {
                        4
                    } else {
                        6
                    };
                    self.results_page = self.results_page.min(count.saturating_sub(1) / rows);
                    for place in results
                        .into_iter()
                        .skip(self.results_page * rows)
                        .take(rows)
                    {
                        let mut text = format!(
                            "{}  ·  {}",
                            place.name,
                            format_position(place.latitude, place.longitude)
                        );
                        if extent.is_some() && !place.inside(extent) {
                            text.push_str("  ·  outside this region");
                        }
                        if ui
                            .selectable_label(
                                self.candidate.as_ref().is_some_and(|candidate| {
                                    candidate.label == place.name
                                        && candidate.latitude == place.latitude
                                        && candidate.longitude == place.longitude
                                }),
                                text,
                            )
                            .clicked()
                        {
                            self.candidate = Some(Candidate::from_place(place));
                            self.map_armed = false;
                        }
                    }
                    if count > rows {
                        ui.horizontal(|ui| {
                            if ui
                                .add_enabled(self.results_page > 0, egui::Button::new("Previous"))
                                .clicked()
                            {
                                self.results_page -= 1;
                            }
                            ui.small(format!(
                                "{} of {}",
                                self.results_page + 1,
                                count.div_ceil(rows)
                            ));
                            if ui
                                .add_enabled(
                                    (self.results_page + 1) * rows < count,
                                    egui::Button::new("Next"),
                                )
                                .clicked()
                            {
                                self.results_page += 1;
                            }
                        });
                    }
                }
                Err(error) => {
                    ui.colored_label(
                        theme::paint(eew_viz::tokens::status::WARN),
                        format!("Place search is unavailable: {error}"),
                    );
                }
            }

            ui.add_space(4.);
        }
        if method == 2 {
            let map_text = if self.map_armed {
                "Click your location on the map… (Cancel)"
            } else {
                "Choose on map"
            };
            if ui
                .button(map_text)
                .on_hover_text("Click the map to choose a location, then save it.")
                .clicked()
            {
                self.map_armed = !self.map_armed;
            }
        }
        if method == 1 {
            ui.horizontal(|ui| {
                let label = ui.label("Latitude");
                ui.add(egui::TextEdit::singleline(&mut self.latitude).desired_width(90.))
                    .labelled_by(label.id);
                let label = ui.label("Longitude");
                ui.add(egui::TextEdit::singleline(&mut self.longitude).desired_width(90.))
                    .labelled_by(label.id);
            });
            if ui.button("Use these coordinates").clicked() {
                self.use_typed();
            }
            if let Some(error) = &self.typed_error {
                ui.colored_label(theme::paint(eew_viz::tokens::status::WARN), error);
            }
        }

        ui.separator();
        match &self.candidate {
            Some(candidate) => {
                ui.label(RichText::new(candidate.describe()).strong());
            }
            None => {
                ui.weak("Choose a place, click the map or enter coordinates.");
            }
        }
        if let Some(error) = &self.save_error {
            ui.colored_label(theme::paint(eew_viz::tokens::status::WARN), error);
        }
        if let Some((text, error)) = status {
            if error {
                ui.colored_label(theme::paint(eew_viz::tokens::status::WARN), text);
            } else {
                ui.small(text);
            }
        }
        ui.horizontal(|ui| {
            if let Some(candidate) = self.candidate.clone()
                && ui
                    .add_enabled(!busy, egui::Button::new("Save location"))
                    .clicked()
            {
                self.save_error = None;
                action = Some(Action::Save(candidate));
            }
            if current.is_some()
                && ui
                    .add_enabled(!busy, egui::Button::new("Remove saved location"))
                    .clicked()
            {
                action = Some(Action::Remove);
            }
        });
        if matches!(action, Some(Action::Close)) {
            self.close();
        }
        action
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(name: &str, latitude: f64, longitude: f64, rank: u8) -> Place {
        Place::new(name.to_owned(), latitude, longitude, rank, false)
    }

    #[test]
    fn bundled_gazetteer_finds_both_regions_offline() -> Result<(), String> {
        let gazetteer = Gazetteer::bundled()?;
        let southern_california = [-121.2, 31.55, -115.1, 36.4];
        let found = gazetteer.search("pasad", Some(southern_california));
        assert_eq!(found.first().map(|p| p.name.as_str()), Some("Pasadena"));
        let found = gazetteer.search("lyon", Some([-5.8, 41.0, 9.9, 51.5]));
        assert_eq!(found.first().map(|p| p.name.as_str()), Some("Lyon"));
        assert!(gazetteer.search("l", None).is_empty());
        Ok(())
    }

    #[test]
    fn search_folds_accents_matches_word_starts_and_prefers_the_region() {
        let gazetteer = Gazetteer::from_places(vec![
            place("San José", 37.3, -121.9, 1),
            place("José Island", 10.0, 10.0, 0),
            place("Pasadena", 34.15, -118.14, 3),
            place("Pasadena", 34.16, -118.14, 4),
            place("Pasadena", 29.69, -95.2, 2),
        ]);
        let names: Vec<_> = gazetteer
            .search("jose", None)
            .iter()
            .map(|p| p.name.as_str())
            .collect();
        assert_eq!(names, ["José Island", "San José"]);
        let southern_california = Some([-121.2, 31.55, -115.1, 36.4]);
        let inside = gazetteer.search("Pasadena", southern_california);
        assert_eq!(inside.len(), 2, "one Pasadena per town");
        assert!((inside[0].latitude - 34.15).abs() < 1e-9, "region first");
        assert!(inside[0].inside(southern_california) && !inside[1].inside(southern_california));
        assert!(
            gazetteer.search("adena", None).is_empty(),
            "no mid-word match"
        );
    }

    #[test]
    fn typed_coordinates_accept_signs_and_hemispheres_and_refuse_nonsense() {
        assert_eq!(parse_degrees("34.05", 'N', 'S', 90.0), Ok(34.05));
        assert_eq!(parse_degrees(" 118.24 W ", 'E', 'W', 180.0), Ok(-118.24));
        assert_eq!(parse_degrees("-118.24°", 'E', 'W', 180.0), Ok(-118.24));
        assert!(parse_degrees("91", 'N', 'S', 90.0).is_err());
        assert!(parse_degrees("NaN", 'N', 'S', 90.0).is_err());
        assert!(parse_degrees("north", 'N', 'S', 90.0).is_err());
    }

    #[test]
    fn map_pick_needs_arming_and_scales_uncertainty_with_the_map() {
        let mut picker = Picker::default();
        assert!(!picker.accept_map_pick(34.0, -118.0, 10.0), "closed picker");
        picker.open();
        assert!(!picker.accept_map_pick(34.0, -118.0, 10.0), "not armed");
        picker.map_armed = true;
        assert!(picker.accept_map_pick(34.0, -118.0, 2.0));
        assert!(!picker.map_armed(), "one click only");
        let candidate = picker.candidate.clone().expect("candidate");
        assert_eq!(
            candidate.uncertainty_metres,
            MIN_MAP_PICK_UNCERTAINTY_METRES
        );
        assert_eq!(candidate.source, LocationSource::MapClick);
        picker.map_armed = true;
        assert!(picker.accept_map_pick(34.0, -118.0, 1_000.0));
        assert_eq!(
            picker.candidate.as_ref().map(|c| c.uncertainty_metres),
            Some(8_000.0)
        );
    }

    #[test]
    fn every_entry_method_yields_a_private_admitted_draft() -> Result<(), String> {
        let gazetteer = Gazetteer::bundled()?;
        let at = ProtocolTimestamp::from_utc(
            eew_domain::UtcTimestamp::from_unix_nanos(1_796_100_000_000_000_000)
                .map_err(|error| error.to_string())?,
        );
        let place = Candidate::from_place(gazetteer.search("Lyon", None)[0]);
        let mut picker = Picker::default();
        picker.open();
        picker.map_armed = true;
        assert!(picker.accept_map_pick(45.76, 4.84, 30.0));
        let map = picker.candidate.clone().ok_or("map candidate")?;
        picker.latitude = "45.76".to_owned();
        picker.longitude = "4.84 E".to_owned();
        picker.use_typed();
        let typed = picker.candidate.clone().ok_or("typed candidate")?;
        for (candidate, source) in [
            (&place, LocationSource::Manual),
            (&map, LocationSource::MapClick),
            (&typed, LocationSource::Manual),
        ] {
            let draft = candidate.draft(at, SitePersistencePolicy::LocalFile);
            assert_eq!(draft.location_source, source);
            assert_eq!(draft.location_provider, None);
            assert_eq!(draft.privacy, SitePrivacyPolicy::PrivateLocalExact);
            assert!(draft.active);
            draft
                .validate_current_command()
                .map_err(|error| format!("{source:?}: {error}"))?;
        }
        assert_eq!(place.uncertainty_metres, WORLD_PLACE_UNCERTAINTY_METRES);
        assert_eq!(typed.uncertainty_metres, TYPED_UNCERTAINTY_METRES);
        assert_eq!(
            precision_text(place.uncertainty_metres),
            "within about 5 km"
        );
        assert_eq!(format_position(34.05, -118.24), "34.05°N 118.24°W");
        Ok(())
    }
}
