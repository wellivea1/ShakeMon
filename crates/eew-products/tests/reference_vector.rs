//! Cross-language contract tests against the frozen Python reference vector.
//!
//! The fixture is produced by `research/eew-reference`, an independent
//! implementation written against the same accepted contracts. These tests
//! recompute the same quantities in Rust and compare them value for value, so
//! a divergence in coordinate convention, row order, patch identity, rupture
//! timing, arrival minimization, or intensity conversion fails here rather than
//! surfacing later as a quietly mirrored or mistimed map.
//!
//! ## Tolerance basis
//!
//! The reference encoder rounds every float to nine decimal places before
//! hashing, so a value read back from the fixture already carries up to
//! `5e-10` of absolute rounding error. Both implementations use IEEE-754
//! doubles and apply the same operations in the same order, so the only other
//! expected difference is at most a few ULP from the two standard libraries'
//! transcendental functions.
//!
//! `ABSOLUTE_TOLERANCE` is therefore set to `2e-9`: the rounding bound with
//! room for ULP-level differences, and nothing more. The largest deviation
//! actually observed across patch onsets, arrival surfaces, and intensity
//! conversions is `5.04e-10`, which sits exactly at the encoder rounding limit.
//! A failure at this level means the two implementations genuinely disagree.

use std::{collections::BTreeSet, error::Error};

use eew_products::{
    arrival::{
        ArrivalFieldRequest, Phase, VelocityModel, finite_fault_arrival_field,
        point_source_arrival_field,
    },
    geometry::GeoPoint,
    grid::Grid,
    ground_motion::ProductKind,
    intensity::mmi_from_pga,
    rupture::{PatchState, RectangularFault, patch_states},
};
use serde_json::Value;

/// See the tolerance basis in the module documentation.
const ABSOLUTE_TOLERANCE: f64 = 2e-9;

const FIXTURE: &str = include_str!("../../../tests/fixtures/eew-reference-vector/v1/scenario.json");

type TestResult = Result<(), Box<dyn Error>>;

fn vector() -> Result<Value, Box<dyn Error>> {
    Ok(serde_json::from_str(FIXTURE)?)
}

fn at<'a>(value: &'a Value, path: &str) -> Result<&'a Value, Box<dyn Error>> {
    value
        .pointer(path)
        .ok_or_else(|| format!("missing field at {path}").into())
}

fn number(value: &Value, path: &str) -> Result<f64, Box<dyn Error>> {
    at(value, path)?
        .as_f64()
        .ok_or_else(|| format!("field at {path} is not numeric").into())
}

fn text<'a>(value: &'a Value, path: &str) -> Result<&'a str, Box<dyn Error>> {
    at(value, path)?
        .as_str()
        .ok_or_else(|| format!("field at {path} is not a string").into())
}

fn count(value: &Value, path: &str) -> Result<u32, Box<dyn Error>> {
    let raw = at(value, path)?
        .as_u64()
        .ok_or_else(|| -> Box<dyn Error> { format!("field at {path} is not an integer").into() })?;
    Ok(u32::try_from(raw)?)
}

fn array<'a>(value: &'a Value, path: &str) -> Result<&'a Vec<Value>, Box<dyn Error>> {
    at(value, path)?
        .as_array()
        .ok_or_else(|| format!("field at {path} is not an array").into())
}

fn floats(value: &Value, path: &str) -> Result<Vec<f64>, Box<dyn Error>> {
    array(value, path)?
        .iter()
        .map(|entry| {
            entry
                .as_f64()
                .ok_or_else(|| format!("non-numeric entry in {path}").into())
        })
        .collect()
}

/// Rebuilds the fixture's grid through the Rust contract.
fn fixture_grid(vector: &Value) -> Result<Grid, Box<dyn Error>> {
    let grid = at(vector, "/arrival_fields/0/grid")?;
    Ok(Grid::new(
        text(grid, "/grid_id")?,
        number(grid, "/min_latitude_deg")?,
        number(grid, "/max_latitude_deg")?,
        number(grid, "/min_longitude_deg")?,
        number(grid, "/max_longitude_deg")?,
        count(grid, "/rows")?,
        count(grid, "/columns")?,
    )?)
}

/// Rebuilds the fixture's finite fault through the Rust contract.
fn fixture_fault(vector: &Value) -> Result<RectangularFault, Box<dyn Error>> {
    let revision = array(vector, "/source_revisions")?
        .iter()
        .find(|revision| revision["representation"] == "rectangular_finite_fault")
        .ok_or("the vector must contain a finite-fault revision")?;
    let fault = at(revision, "/fault")?;
    let center = GeoPoint::new(
        number(fault, "/center/latitude_deg")?,
        number(fault, "/center/longitude_deg")?,
        number(fault, "/center/depth_km")?,
    )?;
    Ok(RectangularFault::new(
        center,
        number(fault, "/strike_deg")?,
        number(fault, "/dip_deg")?,
        number(fault, "/length_km")?,
        number(fault, "/width_km")?,
        number(fault, "/hypocenter_along_fraction")?,
        number(fault, "/hypocenter_down_fraction")?,
        number(fault, "/rupture_velocity_km_s")?,
    )?)
}

fn fixture_velocity_model(vector: &Value) -> Result<VelocityModel, Box<dyn Error>> {
    let model = at(vector, "/velocity_model")?;
    Ok(VelocityModel::new(
        text(model, "/model_id")?,
        number(model, "/p_velocity_km_s")?,
        number(model, "/s_velocity_km_s")?,
        number(model, "/fractional_uncertainty")?,
    )?)
}

fn arrival_field<'a>(
    vector: &'a Value,
    phase: &str,
    representation: &str,
) -> Result<&'a Value, Box<dyn Error>> {
    array(vector, "/arrival_fields")?
        .iter()
        .find(|field| field["phase"] == phase && field["source_representation"] == representation)
        .ok_or_else(|| format!("no {phase} field with representation {representation}").into())
}

fn ground_motion_grid<'a>(vector: &'a Value, kind: &str) -> Result<&'a Value, Box<dyn Error>> {
    array(vector, "/ground_motion_grids")?
        .iter()
        .find(|grid| grid["product_kind"] == kind)
        .ok_or_else(|| format!("no ground-motion grid of kind {kind}").into())
}

fn request<'a>(phase: Phase, model: &'a VelocityModel, grid: &'a Grid) -> ArrivalFieldRequest<'a> {
    ArrivalFieldRequest {
        product_id: "rust".to_owned(),
        source_revision_id: "rust".to_owned(),
        phase,
        origin_time_s: 0.0,
        model,
        grid,
        evidence_class: "synthetic_reference".to_owned(),
    }
}

/// Compares a computed surface against the reference, naming the first cell
/// that disagrees so a failure is diagnosable rather than merely red.
fn compare_surface(label: &str, computed: &[f64], reference: &Value, path: &str) -> TestResult {
    let expected = floats(reference, path)?;
    if computed.len() != expected.len() {
        return Err(format!(
            "{label}{path}: rust produced {} values, reference has {}",
            computed.len(),
            expected.len()
        )
        .into());
    }
    for (index, (value, want)) in computed.iter().zip(expected.iter()).enumerate() {
        let difference = (value - want).abs();
        if difference >= ABSOLUTE_TOLERANCE {
            return Err(format!(
                "{label}{path}[{index}]: rust {value} vs reference {want} \
                 (difference {difference:.3e} exceeds {ABSOLUTE_TOLERANCE:.0e})"
            )
            .into());
        }
    }
    Ok(())
}

#[test]
fn fixture_identity_is_the_expected_frozen_vector() -> TestResult {
    let vector = vector()?;
    assert_eq!(
        text(&vector, "/scenario_id")?,
        "eew.reference.scenario.finite-fault-demo/1"
    );
    assert_eq!(
        text(&vector, "/canonical_sha256")?,
        "9faaecccc71eae7a4ed06fb97a20c3e2563fd53a3cabc155f40880b15adb8b66"
    );
    Ok(())
}

#[test]
fn grid_cell_centres_and_ordering_agree() -> TestResult {
    let vector = vector()?;
    let grid = fixture_grid(&vector)?;
    let centers = grid.cell_centers()?;
    let reference = at(&vector, "/arrival_fields/0/grid")?;

    let max_lat = number(reference, "/max_latitude_deg")?;
    let min_lat = number(reference, "/min_latitude_deg")?;
    let min_lon = number(reference, "/min_longitude_deg")?;
    let max_lon = number(reference, "/max_longitude_deg")?;

    let lat_step = (max_lat - min_lat) / f64::from(grid.rows());
    let lon_step = (max_lon - min_lon) / f64::from(grid.columns());
    assert!((centers[0].latitude_deg() - (max_lat - 0.5 * lat_step)).abs() < ABSOLUTE_TOLERANCE);
    assert!((centers[0].longitude_deg() - (min_lon + 0.5 * lon_step)).abs() < ABSOLUTE_TOLERANCE);

    // Row 0 must be the northernmost row in both implementations. A flipped
    // convention would mirror every field product without changing a value.
    assert_eq!(text(reference, "/row_order")?, "north_to_south");
    assert_eq!(text(reference, "/column_order")?, "west_to_east");
    let last = centers.len() - 1;
    assert!(centers[last].latitude_deg() < centers[0].latitude_deg());
    assert!(centers[last].longitude_deg() > centers[0].longitude_deg());
    Ok(())
}

#[test]
fn fault_patch_identity_and_rupture_times_agree() -> TestResult {
    let vector = vector()?;
    let fault = fixture_fault(&vector)?;
    let along = count(&vector, "/rupture_progress/along_patch_count")?;
    let down = count(&vector, "/rupture_progress/down_patch_count")?;

    let patches = fault.discretize(along, down)?;
    let reference = array(&vector, "/rupture_progress/patches")?;
    assert_eq!(patches.len(), reference.len());

    for (patch, expected) in patches.iter().zip(reference.iter()) {
        assert_eq!(patch.patch_id, text(expected, "/patch_id")?);
        assert_eq!(patch.along_index, count(expected, "/along_index")?);
        assert_eq!(patch.down_index, count(expected, "/down_index")?);

        let onset = number(expected, "/rupture_onset_s")?;
        assert!(
            (patch.rupture_onset_s - onset).abs() < ABSOLUTE_TOLERANCE,
            "patch {} onset: rust {} vs reference {onset}",
            patch.patch_id,
            patch.rupture_onset_s
        );
        assert!(
            (patch.center.latitude_deg() - number(expected, "/latitude_deg")?).abs()
                < ABSOLUTE_TOLERANCE
        );
        assert!(
            (patch.center.longitude_deg() - number(expected, "/longitude_deg")?).abs()
                < ABSOLUTE_TOLERANCE
        );
        assert!(
            (patch.center.depth_km() - number(expected, "/depth_km")?).abs() < ABSOLUTE_TOLERANCE
        );
    }
    Ok(())
}

#[test]
fn rupture_state_partition_agrees_and_is_genuinely_partial() -> TestResult {
    let vector = vector()?;
    let fault = fixture_fault(&vector)?;
    let elapsed = number(&vector, "/rupture_progress/elapsed_s")?;
    let patches = fault.discretize(20, 6)?;
    let states = patch_states(&patches, elapsed);

    for (state, expected) in states
        .iter()
        .zip(array(&vector, "/rupture_progress/patches")?)
    {
        let expected_state = match text(expected, "/state")? {
            "ruptured" => PatchState::Ruptured,
            "unruptured" => PatchState::Unruptured,
            other => return Err(format!("unexpected patch state {other}").into()),
        };
        assert_eq!(*state, expected_state);
    }

    // The frozen instant must be genuinely partial, or the display state it
    // exists to exercise proves nothing.
    assert!(states.contains(&PatchState::Ruptured));
    assert!(states.contains(&PatchState::Unruptured));
    Ok(())
}

#[test]
fn point_source_arrival_field_agrees() -> TestResult {
    let vector = vector()?;
    let grid = fixture_grid(&vector)?;
    let model = fixture_velocity_model(&vector)?;
    let hypocenter = fixture_fault(&vector)?.hypocenter()?;

    let reference = arrival_field(&vector, "P", "point_source")?;
    let computed = point_source_arrival_field(request(Phase::P, &model, &grid), &hypocenter)?;

    compare_surface("point P ", &computed.earliest_s, reference, "/earliest_s")?;
    compare_surface("point P ", &computed.nominal_s, reference, "/nominal_s")?;
    compare_surface("point P ", &computed.latest_s, reference, "/latest_s")?;
    Ok(())
}

#[test]
fn finite_fault_arrival_fields_and_controlling_patches_agree() -> TestResult {
    let vector = vector()?;
    let grid = fixture_grid(&vector)?;
    let model = fixture_velocity_model(&vector)?;
    let patches = fixture_fault(&vector)?.discretize(20, 6)?;

    for (phase, label) in [(Phase::P, "P"), (Phase::S, "S")] {
        let reference = arrival_field(&vector, label, "rectangular_finite_fault")?;
        let computed = finite_fault_arrival_field(request(phase, &model, &grid), &patches)?;

        compare_surface(label, &computed.earliest_s, reference, "/earliest_s")?;
        compare_surface(label, &computed.nominal_s, reference, "/nominal_s")?;
        compare_surface(label, &computed.latest_s, reference, "/latest_s")?;

        let expected_patches = array(reference, "/controlling_patch_id")?;
        assert_eq!(computed.controlling_patch_id.len(), expected_patches.len());
        for (index, (mine, want)) in computed
            .controlling_patch_id
            .iter()
            .zip(expected_patches.iter())
            .enumerate()
        {
            assert_eq!(
                mine.as_deref(),
                want.as_str(),
                "{label} controlling patch at cell {index}"
            );
        }
    }
    Ok(())
}

#[test]
fn s_arrives_after_p_in_every_cell_of_the_fixture() -> TestResult {
    let vector = vector()?;
    let p = floats(
        arrival_field(&vector, "P", "rectangular_finite_fault")?,
        "/nominal_s",
    )?;
    let s = floats(
        arrival_field(&vector, "S", "rectangular_finite_fault")?,
        "/nominal_s",
    )?;
    assert_eq!(p.len(), s.len());
    for (index, (p_time, s_time)) in p.iter().zip(s.iter()).enumerate() {
        assert!(
            s_time > p_time,
            "cell {index}: S {s_time} does not follow P {p_time}"
        );
    }
    Ok(())
}

#[test]
fn mmi_conversion_agrees_cell_for_cell() -> TestResult {
    let vector = vector()?;
    let prediction = ground_motion_grid(&vector, "source_prediction")?;
    let values = floats(prediction, "/values")?;

    let reference = array(&vector, "/intensity_grids")?
        .iter()
        .find(|grid| grid["derived_from_product_id"] == prediction["product_id"])
        .ok_or("an intensity grid derived from the source prediction")?;
    assert_eq!(text(reference, "/basis_measure")?, "pga");
    assert_eq!(
        text(reference, "/conversion_model")?,
        "worden2012_california_pga_to_mmi"
    );

    let expected = floats(reference, "/values")?;
    assert_eq!(values.len(), expected.len());
    for (index, (pga, want)) in values.iter().zip(expected.iter()).enumerate() {
        let mine = mmi_from_pga(pga.max(1e-6))?.value;
        assert!(
            (mine - want).abs() < ABSOLUTE_TOLERANCE,
            "cell {index}: rust MMI {mine} vs reference {want} for PGA {pga}"
        );
    }
    Ok(())
}

#[test]
fn every_reference_product_kind_maps_onto_the_rust_enum() -> TestResult {
    let vector = vector()?;
    let mut kinds: BTreeSet<String> = BTreeSet::new();
    for grid in array(&vector, "/ground_motion_grids")? {
        kinds.insert(text(grid, "/product_kind")?.to_owned());
    }

    for kind in &kinds {
        let parsed: ProductKind = serde_json::from_value(Value::String(kind.clone()))?;
        assert_eq!(parsed.label(), kind);
    }

    // All four distinct kinds must be present; collapsing any two would let a
    // map present a prediction as an observation.
    assert!(kinds.contains("source_prediction"));
    assert!(kinds.contains("observation_updated"));
    assert!(kinds.contains("direct_observed_nowcast"));
    assert!(kinds.contains("fused"));
    Ok(())
}

#[test]
fn source_dependent_products_carry_a_revision_and_the_nowcast_does_not() -> TestResult {
    let vector = vector()?;
    for grid in array(&vector, "/ground_motion_grids")? {
        let kind: ProductKind = serde_json::from_value(grid["product_kind"].clone())?;
        let has_revision = !grid["source_revision_id"].is_null();
        if kind.requires_source_revision() {
            assert!(has_revision, "{} must carry a revision", kind.label());
        }
        if kind == ProductKind::DirectObservedNowcast {
            assert!(
                !has_revision,
                "a direct nowcast must not depend on a source revision"
            );
        }
    }
    Ok(())
}

#[test]
fn the_fixture_declares_its_claim_boundary() -> TestResult {
    let vector = vector()?;
    let boundary = at(&vector, "/claim_boundary")?;
    assert_eq!(boundary["experimental"], true);
    assert_eq!(boundary["official_warning_source"], false);
    assert_eq!(boundary["calibrated_regional_model"], false);
    assert_eq!(
        text(boundary, "/attenuation_relation")?,
        "project_authored_synthetic"
    );
    Ok(())
}

#[test]
fn arrival_surfaces_are_ordered_throughout_the_fixture() -> TestResult {
    let vector = vector()?;
    for field in array(&vector, "/arrival_fields")? {
        let earliest = floats(field, "/earliest_s")?;
        let nominal = floats(field, "/nominal_s")?;
        let latest = floats(field, "/latest_s")?;
        for index in 0..nominal.len() {
            assert!(
                earliest[index] <= nominal[index] && nominal[index] <= latest[index],
                "cell {index} violates earliest <= nominal <= latest"
            );
        }
    }
    Ok(())
}
