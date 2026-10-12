//! The inspector model, `planning/14` section 8.2.
//!
//! Section 10 requires the inspector to be the map's complete textual
//! equivalent: any information available only as pixels is a specification
//! bug. That makes this module, not the panel that draws it, the place where
//! "what does the console know about this point" is answered — and it is
//! answered as data, so the answer can be tested without a window.
//!
//! Two rules shape every type here.
//!
//! *Absence is not zero* (section 2.5). A cell a product declines to report
//! becomes [`CellValue::Withheld`], which carries no number at all. There is
//! no path from a missing cell to a printed `0.0`, because the type has no
//! field to put one in.
//!
//! *The comparison is the point* (planning/12 section 9.1). The product table
//! lists **every** kind, including the ones that produced nothing for this
//! run. A source prediction that no observation has yet revised is a fact
//! about the system's state, and it is only visible if the empty row is drawn.

use crate::{camera::DisplayTransform, format, raster::Point};
use eew_products::{
    arrival::{ArrivalField, Phase},
    geometry::{GeoPoint, great_circle_km},
    grid::Grid,
    ground_motion::{CellQuality, GroundMotionGrid, ProductKind, StationObservation},
    rupture::FaultPatch,
};

/// Whether an inspection is following the pointer or held.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hold {
    /// Following the pointer; it will disappear when the pointer moves away.
    Hovering,
    /// Held until explicitly cleared.
    Pinned,
}

impl Hold {
    /// The qualifier shown in the panel header.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Hovering => "(hovering)",
            Self::Pinned => "(pinned)",
        }
    }
}

/// The inspected location.
#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    /// Grid row, counting from the northern edge.
    pub row: u32,
    /// Grid column, counting from the western edge.
    pub column: u32,
    /// Row-major index into per-cell arrays.
    pub index: usize,
    /// The cell centre, which is the position every value is reported at.
    pub location: GeoPoint,
    /// Great-circle distance from the hypocentre, when a source is known.
    pub distance_km: Option<f64>,
    /// Initial bearing from the hypocentre, degrees clockwise from north.
    pub azimuth_deg: Option<f64>,
}

impl Target {
    /// The cell identity as shown in the panel.
    #[must_use]
    pub fn cell_id(&self) -> String {
        format!("r{:03}c{:03}", self.row, self.column)
    }
}

/// One phase's arrival state at the target.
#[derive(Clone, Debug, PartialEq)]
pub struct ArrivalRow {
    /// Which phase.
    pub phase: Phase,
    /// Arrived, or pending with a countdown. Never a negative countdown.
    pub state: format::Arrival,
    /// Start of the modelled interval, seconds after origin.
    pub earliest_s: f64,
    /// End of the modelled interval, seconds after origin.
    pub latest_s: f64,
    /// The fault patch whose contribution set the nominal time.
    pub controlling_patch: Option<String>,
    /// Whether the field extrapolated beyond its support to reach this cell.
    pub extrapolated: bool,
}

impl ArrivalRow {
    /// The interval width, which is the modelled uncertainty at this cell.
    #[must_use]
    pub fn interval_s(&self) -> f64 {
        (self.latest_s - self.earliest_s).max(0.0)
    }
}

/// What a product reports for one cell.
///
/// The withheld variant deliberately carries no number.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CellValue {
    /// A value the product stands behind.
    Reported {
        /// The value, in the product's declared units.
        value: f64,
        /// Natural-log standard deviation.
        sigma_ln: f64,
    },
    /// A reported value whose spatial uncertainty is unknown.
    ReportedUnknownUncertainty { value: f64 },
    /// The product covers this cell but declines to report a value.
    Withheld {
        /// Why it declines.
        quality: CellQuality,
    },
}

impl CellValue {
    /// The value, when there is one.
    #[must_use]
    pub const fn value(self) -> Option<f64> {
        match self {
            Self::Reported { value, .. } | Self::ReportedUnknownUncertainty { value } => {
                Some(value)
            }
            Self::Withheld { .. } => None,
        }
    }
}

/// A product's report for the target cell.
#[derive(Clone, Debug, PartialEq)]
pub struct PresentRow {
    /// The product's stable identity.
    pub product_id: String,
    /// Measure label, e.g. `PGA`.
    pub measure: String,
    /// Units of the value.
    pub units: String,
    /// What the product says about this cell.
    pub value: CellValue,
    /// How many observations contributed.
    pub support_count: u32,
    /// Declared contributing data age, in seconds; nowcasts use the oldest contributor.
    pub age_s: f64,
    /// Whether the value is extrapolated beyond support.
    pub extrapolated: bool,
    /// Whether this product is the one the map is painting.
    pub dominant: bool,
    /// The product's qualification state.
    pub qualification: String,
    /// Whether the kind may only be used for review, never for an alert.
    pub review_only: bool,
}

/// Whether a kind produced anything for this run.
#[derive(Clone, Debug, PartialEq)]
pub enum Availability {
    /// The kind produced a grid covering this cell.
    Present(Box<PresentRow>),
    /// No product of this kind exists. Shown, not omitted.
    NotProduced,
    /// A product exists on a different native grid; no value is reported here.
    DifferentGrid,
}

impl Availability {
    /// The report, when the kind produced one.
    ///
    /// The panel needs this on every row it draws, and so does every test that
    /// asserts what a product said, so the unwrapping lives here rather than
    /// being repeated at each call site.
    #[must_use]
    pub fn present(&self) -> Option<&PresentRow> {
        match self {
            Self::Present(row) => Some(row),
            Self::NotProduced | Self::DifferentGrid => None,
        }
    }
}

/// One row of the product comparison table.
#[derive(Clone, Debug, PartialEq)]
pub struct ProductRow {
    /// The kind this row reports on.
    pub kind: ProductKind,
    /// What that kind has, if anything.
    pub availability: Availability,
}

/// A station's observation, when a station is the inspection target.
#[derive(Clone, Debug, PartialEq)]
pub struct StationRow {
    /// Station identity.
    pub station_id: String,
    /// Observation identity.
    pub observation_id: String,
    /// Measure label.
    pub measure: String,
    /// Units.
    pub units: String,
    /// Observed value.
    pub value: f64,
    /// Natural-log standard deviation.
    pub sigma_ln: f64,
    /// Component convention.
    pub component: String,
    /// Age of the observation, in seconds.
    pub age_s: f64,
    /// Whether the record clipped.
    pub clipped: bool,
    /// Provider quality word.
    pub quality: String,
    /// Distance from the target cell centre, in kilometres.
    pub distance_km: f64,
}

/// One provenance line: what it is, and what it says.
#[derive(Clone, Debug, PartialEq)]
pub struct ProvenanceEntry {
    /// Field name.
    pub name: String,
    /// Field value, already truncated for display where it is a hash.
    pub value: String,
    /// The untruncated value, when the shown one is abbreviated.
    pub full: Option<String>,
}

impl ProvenanceEntry {
    fn plain(name: &str, value: impl Into<String>) -> Self {
        Self {
            name: name.to_owned(),
            value: value.into(),
            full: None,
        }
    }

    fn hash(name: &str, value: &str) -> Self {
        Self {
            name: name.to_owned(),
            value: format::short_hash(value),
            full: Some(value.to_owned()),
        }
    }
}

/// Everything the console knows about one point.
#[derive(Clone, Debug, PartialEq)]
pub struct Inspection {
    /// Whether this is transient or held.
    pub hold: Hold,
    /// Where.
    pub target: Target,
    /// P and S state.
    pub arrivals: Vec<ArrivalRow>,
    /// Every product kind, present or not.
    pub products: Vec<ProductRow>,
    /// The nearest station, when one is within reach of the pointer.
    pub station: Option<StationRow>,
    /// Product identities, revisions, models, and hashes.
    pub provenance: Vec<ProvenanceEntry>,
    /// The qualification of the dominant product.
    pub qualification: String,
}

/// What to inspect against.
///
/// Borrowed rather than owned: the inspection is rebuilt every frame from the
/// products the console already holds, and copying grids per frame would be a
/// per-frame allocation for no gain.
pub struct Subject<'a> {
    /// The grid the map is drawn on.
    pub grid: &'a Grid,
    /// Arrival fields, in display order.
    pub arrivals: &'a [&'a ArrivalField],
    /// Every ground-motion grid the run has produced.
    pub motions: &'a [&'a GroundMotionGrid],
    /// The kind the map is currently painting.
    pub dominant: ProductKind,
    /// Station observations.
    pub stations: &'a [StationObservation],
    /// The hypocentre, when a source estimate exists.
    pub hypocenter: Option<&'a GeoPoint>,
    /// Fault patches, for naming the controlling patch.
    pub patches: &'a [FaultPatch],
    /// Explicit replay clock, seconds after origin. None is reference-only.
    pub clock_s: Option<f64>,
    /// Scenario identity, recorded in provenance.
    pub scenario: &'a str,
}

/// How near the pointer must be to a station to inspect it, in pixels.
pub const STATION_PICK_RADIUS_PX: f32 = 12.0;

/// Builds an inspection for a screen point, or `None` if it is off the grid.
#[must_use]
pub fn probe(
    subject: &Subject<'_>,
    projection: &DisplayTransform,
    point: Point,
    hold: Hold,
) -> Option<Inspection> {
    let (row, column) = projection.cell_at(subject.grid, point)?;
    let location = subject.grid.cell_center(row, column).ok()?;
    let index = (row as usize) * (subject.grid.columns() as usize) + (column as usize);

    let distance_km = subject
        .hypocenter
        .map(|source| great_circle_km(source, &location));
    let azimuth_deg = subject
        .hypocenter
        .map(|source| initial_bearing_deg(source, &location));

    let target = Target {
        row,
        column,
        index,
        location,
        distance_km,
        azimuth_deg,
    };

    let arrivals = subject
        .arrivals
        .iter()
        .filter(|field| same_geometry(&field.grid, subject.grid))
        .filter_map(|field| arrival_row(field, index, subject.clock_s, subject.patches))
        .collect();

    let products = product_rows(subject, index);
    let station = nearest_station(subject, projection, point, &target);
    let provenance = provenance(subject, index);

    let qualification = subject
        .motions
        .iter()
        .find(|grid| grid.product_kind == subject.dominant)
        .map_or_else(|| "unknown".to_owned(), |grid| grid.qualification.clone());

    Some(Inspection {
        hold,
        target,
        arrivals,
        products,
        station,
        provenance,
        qualification,
    })
}

// No display-time resampling of scientific values. Identity may differ while
// exact native cell geometry matches; resolution and bounds must agree.
#[must_use]
pub fn same_geometry(left: &Grid, right: &Grid) -> bool {
    left.crs == right.crs
        && left.rows() == right.rows()
        && left.columns() == right.columns()
        && left.min_latitude_deg() == right.min_latitude_deg()
        && left.max_latitude_deg() == right.max_latitude_deg()
        && left.min_longitude_deg() == right.min_longitude_deg()
        && left.max_longitude_deg() == right.max_longitude_deg()
}

fn arrival_row(
    field: &ArrivalField,
    index: usize,
    clock_s: Option<f64>,
    patches: &[FaultPatch],
) -> Option<ArrivalRow> {
    let nominal = *field.nominal_s.get(index)?;
    let earliest = *field.earliest_s.get(index)?;
    let latest = *field.latest_s.get(index)?;
    if !nominal.is_finite() || nominal >= f64::MAX {
        return None;
    }
    // The half-interval is the uncertainty the formatter renders as `±`.
    let uncertainty = ((latest - earliest) / 2.0).max(0.0);
    let controlling_patch = field
        .controlling_patch_id
        .get(index)
        .and_then(Clone::clone)
        .filter(|id| patches.iter().any(|patch| patch.patch_id == *id));
    Some(ArrivalRow {
        phase: field.phase,
        state: clock_s
            .filter(|time| time.is_finite())
            .map_or(format::Arrival::ReferenceOnly, |time| {
                format::Arrival::classify(nominal, time, Some(uncertainty))
            }),
        earliest_s: earliest,
        latest_s: latest,
        controlling_patch,
        extrapolated: field.extrapolated.get(index).copied().unwrap_or(true),
    })
}

/// Builds one row per product kind, whether or not that kind produced anything.
fn product_rows(subject: &Subject<'_>, index: usize) -> Vec<ProductRow> {
    ALL_KINDS
        .iter()
        .map(|kind| {
            let availability = subject
                .motions
                .iter()
                .find(|grid| grid.product_kind == *kind)
                .map_or(Availability::NotProduced, |grid| {
                    if same_geometry(&grid.grid, subject.grid) {
                        Availability::Present(Box::new(present_row(grid, index, subject.dominant)))
                    } else {
                        Availability::DifferentGrid
                    }
                });
            ProductRow {
                kind: *kind,
                availability,
            }
        })
        .collect()
}

/// Every product kind, in the order the comparison table lists them.
///
/// Ordered by how much observational evidence the kind incorporates, so the
/// table reads from "predicted" down to "measured" and the difference between
/// adjacent rows is the contribution of the evidence.
const ALL_KINDS: [ProductKind; 5] = [
    ProductKind::SourcePrediction,
    ProductKind::ObservationUpdated,
    ProductKind::Fused,
    ProductKind::DirectObservedNowcast,
    ProductKind::FinalizedReference,
];

fn present_row(grid: &GroundMotionGrid, index: usize, dominant: ProductKind) -> PresentRow {
    let quality = grid
        .quality
        .get(index)
        .copied()
        .unwrap_or(CellQuality::Missing);
    // A cell is only reported when the product says it is `Ok`. Every other
    // quality withholds, and withholding carries no number.
    let value = match (quality, grid.values.get(index), grid.sigma_ln.get(index)) {
        (CellQuality::Ok, Some(value), Some(sigma_ln)) if value.is_finite() => {
            CellValue::Reported {
                value: *value,
                sigma_ln: *sigma_ln,
            }
        }
        _ => CellValue::Withheld { quality },
    };
    PresentRow {
        product_id: grid.product_id.clone(),
        measure: grid.measure.clone(),
        units: grid.units.clone(),
        value,
        support_count: grid.support_count.get(index).copied().unwrap_or(0),
        age_s: grid.data_age_s.get(index).copied().unwrap_or(f64::NAN),
        extrapolated: grid.extrapolated.get(index).copied().unwrap_or(true),
        dominant: grid.product_kind == dominant,
        qualification: grid.qualification.clone(),
        review_only: grid.product_kind.is_review_only(),
    }
}

fn nearest_station(
    subject: &Subject<'_>,
    projection: &DisplayTransform,
    point: Point,
    target: &Target,
) -> Option<StationRow> {
    let mut best: Option<(f32, &StationObservation)> = None;
    for observation in subject.stations {
        let marker = projection.project_point(&observation.location);
        let separation = (marker.x - point.x).hypot(marker.y - point.y);
        if separation > STATION_PICK_RADIUS_PX {
            continue;
        }
        if best.is_none_or(|(closest, _)| separation < closest) {
            best = Some((separation, observation));
        }
    }
    let (_, observation) = best?;
    Some(StationRow {
        station_id: observation.station_id.clone(),
        observation_id: observation.observation_id.clone(),
        measure: observation.measure.clone(),
        units: observation.units.clone(),
        value: observation.value,
        sigma_ln: observation.sigma_ln,
        component: observation.component.clone(),
        age_s: observation.data_age_s,
        clipped: observation.clipped,
        quality: observation.quality.clone(),
        distance_km: great_circle_km(&observation.location, &target.location),
    })
}

fn provenance(subject: &Subject<'_>, index: usize) -> Vec<ProvenanceEntry> {
    let mut entries = vec![
        ProvenanceEntry::plain("Scenario", subject.scenario),
        ProvenanceEntry::hash("Grid", &subject.grid.grid_id),
        ProvenanceEntry::plain("CRS", subject.grid.crs.clone()),
    ];
    for field in subject.arrivals {
        let phase = field.phase.label();
        if !same_geometry(&field.grid, subject.grid) {
            entries.push(ProvenanceEntry::plain(
                &format!("{phase} native grid"),
                format!(
                    "{}: inspection unavailable at the selected cell; native geometry differs",
                    field.grid.grid_id
                ),
            ));
        }
        entries.push(ProvenanceEntry::plain(
            &format!("{phase} field"),
            field.product_id.clone(),
        ));
        entries.push(ProvenanceEntry::plain(
            &format!("{phase} velocity model"),
            field.velocity_model_id.clone(),
        ));
        entries.push(ProvenanceEntry::plain(
            &format!("{phase} source form"),
            field.source_representation.clone(),
        ));
        entries.push(ProvenanceEntry::plain(
            &format!("{phase} evidence"),
            field.evidence_class.clone(),
        ));
    }
    for grid in subject.motions {
        entries.push(ProvenanceEntry::plain(
            grid.product_kind.label(),
            grid.product_id.clone(),
        ));
        entries.push(ProvenanceEntry::plain(
            &format!("{} model", grid.product_kind.label()),
            grid.model_id.clone(),
        ));
        if let Some(revision) = grid.source_revision_id.as_ref() {
            entries.push(ProvenanceEntry::plain(
                &format!("{} revision", grid.product_kind.label()),
                revision.clone(),
            ));
        }
        if same_geometry(&grid.grid, subject.grid)
            && let Some(support) = grid.support_count.get(index)
        {
            entries.push(ProvenanceEntry::plain(
                &format!("{} support at cell", grid.product_kind.label()),
                support.to_string(),
            ));
        }
    }
    entries
}

/// Initial bearing from one point to another, degrees clockwise from north.
///
/// Display geometry, not a scientific product: it names a direction for the
/// reader and nothing downstream consumes it.
#[must_use]
pub fn initial_bearing_deg(from: &GeoPoint, to: &GeoPoint) -> f64 {
    let from_lat = from.latitude_deg().to_radians();
    let to_lat = to.latitude_deg().to_radians();
    let delta_lon = (to.longitude_deg() - from.longitude_deg()).to_radians();
    let y = delta_lon.sin() * to_lat.cos();
    let x = from_lat.cos() * to_lat.sin() - from_lat.sin() * to_lat.cos() * delta_lon.cos();
    y.atan2(x).to_degrees().rem_euclid(360.0)
}

/// The 16-point compass label for a bearing.
#[must_use]
pub fn compass(bearing_deg: f64) -> &'static str {
    const POINTS: [&str; 16] = [
        "N", "NNE", "NE", "ENE", "E", "ESE", "SE", "SSE", "S", "SSW", "SW", "WSW", "W", "WNW",
        "NW", "NNW",
    ];
    // Integer arithmetic in hundredths of a degree. A sector is 22.5 degrees
    // wide and centred on its bearing, so the boundaries fall on halves; in
    // hundredths the half-width is the exact integer 1125, and the rounding a
    // float index would need at those boundaries never happens.
    let hundredths = hundredths_of_a_degree(bearing_deg);
    let sector = ((hundredths + 1125) / 2250).rem_euclid(16);
    POINTS[usize::try_from(sector).unwrap_or(0)]
}

/// A bearing in hundredths of a degree, wrapped into `[0, 36000)`.
#[expect(
    clippy::cast_possible_truncation,
    reason = "the value is wrapped into [0, 36000) before conversion"
)]
fn hundredths_of_a_degree(bearing_deg: f64) -> i64 {
    if !bearing_deg.is_finite() {
        return 0;
    }
    (bearing_deg.rem_euclid(360.0) * 100.0).round() as i64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::Rect;
    use eew_products::{
        arrival::{ArrivalFieldRequest, VelocityModel, finite_fault_arrival_field},
        rupture::RectangularFault,
    };

    fn grid() -> Grid {
        Grid::new("probe-test", 35.0, 36.0, -118.0, -117.0, 10, 10).expect("valid grid")
    }

    fn projection(grid: &Grid) -> DisplayTransform {
        DisplayTransform::fit_grid(grid, Rect::new(0.0, 0.0, 200.0, 200.0), 1.0)
            .expect("supported projection")
    }

    fn motion(grid: &Grid, kind: ProductKind, missing_index: Option<usize>) -> GroundMotionGrid {
        let count = grid.cell_count();
        let quality = (0..count)
            .map(|index| {
                if Some(index) == missing_index {
                    CellQuality::Missing
                } else {
                    CellQuality::Ok
                }
            })
            .collect();
        GroundMotionGrid {
            schema_version: GroundMotionGrid::SCHEMA.to_owned(),
            product_id: format!("test-{}", kind.label()),
            product_kind: kind,
            measure: "PGA".to_owned(),
            units: "cm/s^2".to_owned(),
            source_revision_id: Some("test:1".to_owned()),
            grid: grid.clone(),
            values: vec![42.0; count],
            sigma_ln: vec![0.5; count],
            support_count: vec![3; count],
            nearest_observation_km: vec![None; count],
            data_age_s: vec![1.0; count],
            extrapolated: vec![false; count],
            quality,
            model_id: "test-model".to_owned(),
            qualification: "development_unqualified".to_owned(),
            expiry_time_s: None,
        }
    }

    fn subject<'a>(
        grid: &'a Grid,
        motions: &'a [&'a GroundMotionGrid],
        stations: &'a [StationObservation],
    ) -> Subject<'a> {
        Subject {
            grid,
            arrivals: &[],
            motions,
            dominant: ProductKind::SourcePrediction,
            stations,
            hypocenter: None,
            patches: &[],
            clock_s: Some(5.0),
            scenario: "test",
        }
    }

    #[test]
    fn inspection_withholds_products_and_arrivals_on_other_native_grids() {
        let grid = grid();
        let native = Grid::new(
            "other-native",
            grid.min_latitude_deg(),
            grid.max_latitude_deg(),
            grid.min_longitude_deg(),
            grid.max_longitude_deg(),
            2,
            2,
        )
        .unwrap();
        let prediction = motion(&native, ProductKind::SourcePrediction, None);
        let motions = [&prediction];
        let field = ArrivalField {
            schema_version: ArrivalField::SCHEMA.to_owned(),
            product_id: "arrival.other".to_owned(),
            source_revision_id: "source.1".to_owned(),
            phase: Phase::P,
            source_representation: "point".to_owned(),
            velocity_model_id: "authored".to_owned(),
            grid: native,
            earliest_s: vec![1.0; 4],
            nominal_s: vec![2.0; 4],
            latest_s: vec![3.0; 4],
            controlling_patch_id: vec![None; 4],
            extrapolated: vec![false; 4],
            evidence_class: "authored".to_owned(),
        };
        let fields = [&field];
        let mut subject = subject(&grid, &motions, &[]);
        subject.arrivals = &fields;
        let inspection = probe(
            &subject,
            &projection(&grid),
            Point::new(100.0, 100.0),
            Hold::Pinned,
        )
        .unwrap();
        assert!(inspection.arrivals.is_empty());
        assert_eq!(
            inspection.products[0].availability,
            Availability::DifferentGrid
        );
        assert!(
            inspection
                .provenance
                .iter()
                .any(|p| p.value.contains("native geometry differs"))
        );
        assert!(
            !inspection
                .provenance
                .iter()
                .any(|p| p.name.contains("support at cell"))
        );
    }

    #[test]
    fn a_probe_outside_the_grid_reports_nothing() {
        let grid = grid();
        let projection = projection(&grid);
        let subject = subject(&grid, &[], &[]);
        for point in [
            Point::new(-5.0, 100.0),
            Point::new(205.0, 100.0),
            Point::new(100.0, -5.0),
            Point::new(100.0, 205.0),
        ] {
            assert!(
                probe(&subject, &projection, point, Hold::Hovering).is_none(),
                "{point:?} is off the grid and must not resolve to a cell"
            );
        }
    }

    /// Row 0 is the northern edge, matching `Grid::cell_center`. Getting this
    /// backwards would report a cell mirrored about the equator of the view.
    #[test]
    fn the_top_left_pixel_is_the_north_west_cell() {
        let grid = grid();
        let projection = projection(&grid);
        let subject = subject(&grid, &[], &[]);
        // The north-west corner of the *content* rect. The projection fits the
        // grid at one scale, so a square viewport around a grid whose degrees
        // are not square leaves a margin, and the viewport's own corner is off
        // the grid entirely.
        let content = projection.content();
        let inspection = probe(
            &subject,
            &projection,
            Point::new(content.x + 1.0, content.y + 1.0),
            Hold::Hovering,
        )
        .expect("inside the grid");
        assert_eq!((inspection.target.row, inspection.target.column), (0, 0));
        assert!(inspection.target.location.latitude_deg() > 35.9);
        assert!(inspection.target.location.longitude_deg() < -117.9);
    }

    /// The round trip must land back on the cell it started from, or a click
    /// would report a neighbour's values.
    #[test]
    fn projecting_a_cell_centre_and_probing_it_returns_the_same_cell() {
        let grid = grid();
        let projection = projection(&grid);
        let subject = subject(&grid, &[], &[]);
        for row in 0..grid.rows() {
            for column in 0..grid.columns() {
                let centre = grid.cell_center(row, column).expect("valid cell");
                let point = projection.project_point(&centre);
                let inspection =
                    probe(&subject, &projection, point, Hold::Hovering).expect("inside the grid");
                assert_eq!(
                    (inspection.target.row, inspection.target.column),
                    (row, column)
                );
            }
        }
    }

    /// Section 2.5, as a type-level guarantee: a withheld cell has no value to
    /// print, so no formatting path can turn it into a zero.
    #[test]
    fn a_missing_cell_yields_no_number_at_all() {
        let grid = grid();
        let projection = projection(&grid);
        let target_index = 44;
        let motion = motion(&grid, ProductKind::SourcePrediction, Some(target_index));
        let motions = [&motion];
        let subject = subject(&grid, &motions, &[]);

        let row = u32::try_from(target_index / 10).expect("small");
        let column = u32::try_from(target_index % 10).expect("small");
        let centre = grid.cell_center(row, column).expect("valid cell");
        let inspection = probe(
            &subject,
            &projection,
            projection.project_point(&centre),
            Hold::Pinned,
        )
        .expect("inside the grid");

        let present = inspection.products[0]
            .availability
            .present()
            .expect("the source prediction is present");
        assert_eq!(
            present.value,
            CellValue::Withheld {
                quality: CellQuality::Missing
            }
        );
        assert_eq!(present.value.value(), None);
    }

    /// Section 8.2: every kind is a row, including the kinds that produced
    /// nothing. The empty row is the evidence that nothing was produced.
    #[test]
    fn the_table_lists_every_kind_even_when_only_one_exists() {
        let grid = grid();
        let projection = projection(&grid);
        let motion = motion(&grid, ProductKind::SourcePrediction, None);
        let motions = [&motion];
        let subject = subject(&grid, &motions, &[]);
        let inspection = probe(
            &subject,
            &projection,
            Point::new(100.0, 100.0),
            Hold::Pinned,
        )
        .expect("inside the grid");

        assert_eq!(inspection.products.len(), ALL_KINDS.len());
        let produced = inspection
            .products
            .iter()
            .filter(|row| row.availability.present().is_some())
            .count();
        assert_eq!(produced, 1);
        let absent = inspection
            .products
            .iter()
            .filter(|row| row.availability == Availability::NotProduced)
            .count();
        assert_eq!(absent, ALL_KINDS.len() - 1);
    }

    #[test]
    fn exactly_one_row_is_marked_dominant() {
        let grid = grid();
        let projection = projection(&grid);
        let prediction = motion(&grid, ProductKind::SourcePrediction, None);
        let updated = motion(&grid, ProductKind::ObservationUpdated, None);
        let motions = [&prediction, &updated];
        let mut subject = subject(&grid, &motions, &[]);
        subject.dominant = ProductKind::ObservationUpdated;

        let inspection = probe(
            &subject,
            &projection,
            Point::new(100.0, 100.0),
            Hold::Pinned,
        )
        .expect("inside the grid");
        let dominant: Vec<ProductKind> = inspection
            .products
            .iter()
            .filter(|row| row.availability.present().is_some_and(|p| p.dominant))
            .map(|row| row.kind)
            .collect();
        assert_eq!(dominant, vec![ProductKind::ObservationUpdated]);
    }

    /// A finalized reference must announce that it is review-only wherever it
    /// appears, so it is never read as what the system knew at the time.
    #[test]
    fn a_finalized_reference_row_declares_itself_review_only() {
        let grid = grid();
        let projection = projection(&grid);
        let reference = motion(&grid, ProductKind::FinalizedReference, None);
        let motions = [&reference];
        let subject = subject(&grid, &motions, &[]);
        let inspection = probe(
            &subject,
            &projection,
            Point::new(100.0, 100.0),
            Hold::Pinned,
        )
        .expect("inside the grid");
        let row = inspection
            .products
            .iter()
            .find(|row| row.kind == ProductKind::FinalizedReference)
            .expect("listed");
        let present = row.availability.present().expect("present");
        assert!(present.review_only);
    }

    #[test]
    fn a_station_is_picked_only_within_the_pick_radius() {
        let grid = grid();
        let projection = projection(&grid);
        let location = GeoPoint::new(35.5, -117.5, 0.0).expect("valid point");
        let station = StationObservation {
            observation_id: "obs-A".to_owned(),
            station_id: "A".to_owned(),
            location,
            measure: "PGA".to_owned(),
            units: "cm/s^2".to_owned(),
            component: "geometric_mean_horizontal".to_owned(),
            value: 12.0,
            sigma_ln: 0.3,
            causality: eew_products::ground_motion::Causality::Causal,
            data_age_s: 1.0,
            clipped: false,
            quality: "ok".to_owned(),
        };
        let stations = [station];
        let subject = subject(&grid, &[], &stations);
        let marker = projection.project_point(&location);

        let on = probe(&subject, &projection, marker, Hold::Hovering).expect("inside the grid");
        assert_eq!(
            on.station.as_ref().map(|row| row.station_id.as_str()),
            Some("A")
        );

        let away = Point::new(marker.x + STATION_PICK_RADIUS_PX + 2.0, marker.y);
        let off = probe(&subject, &projection, away, Hold::Hovering).expect("inside the grid");
        assert!(off.station.is_none());
    }

    /// The arrival row must carry the interval, not just a midpoint: the
    /// interval is the modelled uncertainty and dropping it would present an
    /// estimate as a time.
    #[test]
    fn arrival_rows_carry_the_interval_and_the_controlling_patch() {
        let grid = grid();
        let fault = RectangularFault::new(
            GeoPoint::new(35.5, -117.5, 8.0).expect("valid point"),
            320.0,
            85.0,
            20.0,
            8.0,
            0.3,
            0.5,
            2.8,
        )
        .expect("valid fault");
        let patches = fault.discretize(6, 3).expect("valid discretization");
        let model = VelocityModel::new("test", 6.1, 3.55, 0.06).expect("valid model");
        let field = finite_fault_arrival_field(
            ArrivalFieldRequest {
                product_id: "arrival-P".to_owned(),
                source_revision_id: "test:1".to_owned(),
                phase: Phase::P,
                origin_time_s: 0.0,
                model: &model,
                grid: &grid,
                evidence_class: "synthetic".to_owned(),
            },
            &patches,
        )
        .expect("valid field");

        let fields = [&field];
        let projection = projection(&grid);
        let mut subject = subject(&grid, &[], &[]);
        subject.arrivals = &fields;
        subject.patches = &patches;

        let inspection = probe(&subject, &projection, Point::new(20.0, 20.0), Hold::Pinned)
            .expect("inside the grid");
        let row = inspection.arrivals.first().expect("a P row");
        assert_eq!(row.phase, Phase::P);
        assert!(row.interval_s() > 0.0, "the interval must have width");
        assert!(row.earliest_s <= row.latest_s);
        assert!(
            row.controlling_patch.is_some(),
            "a finite-fault field names the patch that controls each cell"
        );
    }

    /// Section 6.1: no negative countdown can be rendered. At a clock past the
    /// nominal time the state must be `Arrived`, not a signed number.
    #[test]
    fn a_passed_arrival_reads_as_arrived_not_as_a_negative_countdown() {
        let grid = grid();
        let count = grid.cell_count();
        let field = ArrivalField {
            schema_version: ArrivalField::SCHEMA.to_owned(),
            product_id: "arrival-P".to_owned(),
            source_revision_id: "test:1".to_owned(),
            phase: Phase::P,
            source_representation: "finite_fault".to_owned(),
            velocity_model_id: "test".to_owned(),
            grid: grid.clone(),
            earliest_s: vec![1.0; count],
            nominal_s: vec![2.0; count],
            latest_s: vec![3.0; count],
            controlling_patch_id: vec![None; count],
            extrapolated: vec![false; count],
            evidence_class: "synthetic".to_owned(),
        };
        let fields = [&field];
        let projection = projection(&grid);
        let mut subject = subject(&grid, &[], &[]);
        subject.arrivals = &fields;
        subject.clock_s = Some(30.0);

        let inspection = probe(
            &subject,
            &projection,
            Point::new(100.0, 100.0),
            Hold::Pinned,
        )
        .expect("inside the grid");
        let row = inspection.arrivals.first().expect("a P row");
        assert_eq!(row.state, format::Arrival::Arrived);
        assert!(!row.state.render("P").contains('-'));
        subject.clock_s = None;
        let reference = probe(
            &subject,
            &projection,
            Point::new(100.0, 100.0),
            Hold::Pinned,
        )
        .expect("same cell without a replay clock");
        let row = reference
            .arrivals
            .first()
            .expect("original P reference retained");
        assert_eq!(row.state, format::Arrival::ReferenceOnly);
        assert_eq!(
            row.state.render("P"),
            "P conditional reference; no countdown"
        );
        assert_eq!((row.earliest_s, row.latest_s), (1.0, 3.0));
    }

    #[test]
    fn bearings_match_the_cardinal_directions() {
        let origin = GeoPoint::new(35.0, -117.0, 0.0).expect("valid point");
        for (latitude, longitude, expected) in [
            (36.0, -117.0, "N"),
            (34.0, -117.0, "S"),
            (35.0, -116.0, "E"),
            (35.0, -118.0, "W"),
        ] {
            let to = GeoPoint::new(latitude, longitude, 0.0).expect("valid point");
            let bearing = initial_bearing_deg(&origin, &to);
            assert_eq!(compass(bearing), expected, "bearing was {bearing:.1}");
        }
    }

    /// The sector boundaries are where a rounding mistake shows up, so they
    /// are tested directly rather than only at the sector centres.
    #[test]
    fn compass_sectors_are_centred_on_their_bearings() {
        // North spans 348.75 through 11.25, so both boundaries are checked
        // from each side.
        assert_eq!(compass(0.0), "N");
        assert_eq!(compass(359.9), "N");
        assert_eq!(compass(11.2), "N");
        assert_eq!(compass(11.3), "NNE");
        assert_eq!(compass(348.8), "N");
        assert_eq!(compass(348.7), "NNW");
        assert_eq!(compass(22.5), "NNE");
        assert_eq!(compass(45.0), "NE");
        assert_eq!(compass(90.0), "E");
        assert_eq!(compass(180.0), "S");
        assert_eq!(compass(270.0), "W");
    }

    #[test]
    fn provenance_abbreviates_hashes_but_keeps_the_full_value() {
        let grid = Grid::new(
            "9faaeccc1122334455667788990011223344556677889900112233445566778899",
            35.0,
            36.0,
            -118.0,
            -117.0,
            4,
            4,
        )
        .expect("valid grid");
        let projection = projection(&grid);
        let subject = subject(&grid, &[], &[]);
        let inspection = probe(
            &subject,
            &projection,
            Point::new(100.0, 100.0),
            Hold::Pinned,
        )
        .expect("inside the grid");
        let entry = inspection
            .provenance
            .iter()
            .find(|entry| entry.name == "Grid")
            .expect("the grid is recorded");
        assert!(entry.value.len() < grid.grid_id.len());
        assert_eq!(entry.full.as_deref(), Some(grid.grid_id.as_str()));
    }

    /// Section 10: the inspector is the map's textual equivalent, so a probe
    /// that lands on the grid must always be able to say where it landed.
    #[test]
    fn every_inspection_states_its_location_and_hold() {
        let grid = grid();
        let projection = projection(&grid);
        let subject = subject(&grid, &[], &[]);
        for hold in [Hold::Hovering, Hold::Pinned] {
            let inspection = probe(&subject, &projection, Point::new(50.0, 50.0), hold)
                .expect("inside the grid");
            assert_eq!(inspection.hold, hold);
            assert!(!inspection.target.cell_id().is_empty());
            assert!(!format::coordinate(inspection.target.location.latitude_deg()).is_empty());
        }
    }

    /// The row echoes the product's own measure and units. Substituting the
    /// display crate's preferred spelling would quietly relabel a product.
    #[test]
    fn a_row_echoes_the_products_declared_measure_and_units() {
        let grid = grid();
        let projection = projection(&grid);
        let motion = motion(&grid, ProductKind::SourcePrediction, None);
        let motions = [&motion];
        let subject = subject(&grid, &motions, &[]);
        let inspection = probe(
            &subject,
            &projection,
            Point::new(100.0, 100.0),
            Hold::Pinned,
        )
        .expect("inside the grid");
        let present = inspection.products[0]
            .availability
            .present()
            .expect("present");
        assert_eq!(present.measure, motion.measure);
        assert_eq!(present.units, motion.units);
    }
}
