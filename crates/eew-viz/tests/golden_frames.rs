//! Golden frames rendered from the frozen reference vector.
//!
//! `planning/14` section 14 requires these because the console's appearance
//! would otherwise only be checkable by a person looking at a window. Running
//! it on a display is still step zero and catches things no frame comparison
//! can, but a rendered frame committed beside the code is what turns "it looked
//! right once" into a regression gate.
//!
//! The scenes come from `tests/fixtures/eew-reference-vector/v1/scenario.json`,
//! the same frozen vector the cross-language contract tests use. Rendering the
//! real fixture rather than a scene invented here means a change to the vector,
//! to the product-to-scene translation, or to the rasterizer all surface as a
//! frame difference.
//!
//! ## Comparison
//!
//! The rasterizer is deterministic software, so a correct run reproduces each
//! reference byte for byte. Three gates are applied together, because the
//! specification's mean tolerance is not sufficient on its own.
//!
//! Widening a station marker by a single pixel moves the mean CIE76 difference
//! to about 0.75, which is **inside** the specification's limit of 1.0, while
//! the maximum per-channel difference reaches 234. A mean over sixty-four
//! thousand pixels dilutes any local change, so a mean-only gate would accept a
//! marker of the wrong size, a shifted label, or a front drawn one pixel off.
//!
//! So: the mean bounds broad drift, the per-channel maximum catches local
//! change, and exact digest equality catches anything that slips past both.
//! The perceptual numbers still earn their place by reporting *how far* a frame
//! moved, which distinguishes "a marker grew a pixel" from "the ramp inverted".
//!
//! ## Regenerating
//!
//! ```text
//! UPDATE_GOLDEN_FRAMES=1 cargo test -p eew-viz --test golden_frames
//! ```
//!
//! Regenerate only after looking at the result. A golden frame that is updated
//! without being seen records a defect as the new expectation.

use std::{error::Error, fs, path::PathBuf};

use eew_products::{
    arrival::{ArrivalField, Phase},
    geometry::GeoPoint,
    grid::Grid,
    ground_motion::{Causality, CellQuality, GroundMotionGrid, StationObservation},
    rupture::FaultPatch,
};
use eew_viz::{
    camera::DisplayTransform,
    color::Rgb,
    contours::{push_arrival_band, push_arrival_front},
    fields::{FieldOptions, push_ground_motion_grid},
    layout::Rect,
    marks::{push_rupture, push_stations},
    ramp::Measure,
    raster::{Frame, Scene, rasterize},
    tokens::neutral,
};
use serde_json::Value;
use sha2::{Digest, Sha256};

type Fallible<T> = Result<T, Box<dyn Error>>;

/// Converts a pixel count to a coordinate.
///
/// Frame dimensions here are a few hundred pixels, so the conversion is exact;
/// the helper exists so the reason is stated once rather than at each call.
#[expect(
    clippy::cast_precision_loss,
    reason = "frame dimensions are display-sized counts, exact in f32"
)]
fn coordinate(value: u32) -> f32 {
    value as f32
}

/// Frame size. Smaller than a console window on purpose: the frames exist to
/// detect change, and a full-window reference for every case would add tens of
/// megabytes to the repository for no extra signal.
const WIDTH: u32 = 320;
/// Frame height.
const HEIGHT: u32 = 200;

/// Mean CIE76 tolerance, `planning/14` section 14.
const MEAN_DELTA_E: f64 = 1.0;
/// Maximum per-channel tolerance, `planning/14` section 14.
const MAX_CHANNEL_DELTA: u8 = 3;

const VECTOR: &str = include_str!("../../../tests/fixtures/eew-reference-vector/v1/scenario.json");
const GOLDEN_MANIFEST: &str =
    include_str!("../../../tests/fixtures/console-golden/v1/manifest.json");

fn reference_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/console-golden/v1")
}

fn updating() -> bool {
    std::env::var("UPDATE_GOLDEN_FRAMES").is_ok_and(|value| value == "1")
}

fn sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

// ---------------------------------------------------------------------------
// Reading the frozen vector
// ---------------------------------------------------------------------------

fn at<'a>(value: &'a Value, path: &str) -> Fallible<&'a Value> {
    value
        .pointer(path)
        .ok_or_else(|| format!("missing {path} in the frozen vector").into())
}

fn number(value: &Value, path: &str) -> Fallible<f64> {
    at(value, path)?
        .as_f64()
        .ok_or_else(|| format!("{path} is not numeric").into())
}

fn text<'a>(value: &'a Value, path: &str) -> Fallible<&'a str> {
    at(value, path)?
        .as_str()
        .ok_or_else(|| format!("{path} is not a string").into())
}

fn floats(value: &Value, path: &str) -> Fallible<Vec<f64>> {
    at(value, path)?
        .as_array()
        .ok_or_else(|| -> Box<dyn Error> { format!("{path} is not an array").into() })?
        .iter()
        .map(|entry| {
            entry
                .as_f64()
                .ok_or_else(|| format!("non-numeric entry in {path}").into())
        })
        .collect()
}

fn flags(value: &Value, path: &str) -> Fallible<Vec<bool>> {
    Ok(at(value, path)?
        .as_array()
        .ok_or_else(|| -> Box<dyn Error> { format!("{path} is not an array").into() })?
        .iter()
        .map(|entry| entry.as_bool().unwrap_or(false))
        .collect())
}

fn counts(value: &Value, path: &str) -> Fallible<Vec<u32>> {
    Ok(at(value, path)?
        .as_array()
        .ok_or_else(|| -> Box<dyn Error> { format!("{path} is not an array").into() })?
        .iter()
        .map(|entry| u32::try_from(entry.as_u64().unwrap_or(0)).unwrap_or(0))
        .collect())
}

fn read_grid(block: &Value) -> Fallible<Grid> {
    Ok(Grid::new(
        text(block, "/grid_id")?,
        number(block, "/min_latitude_deg")?,
        number(block, "/max_latitude_deg")?,
        number(block, "/min_longitude_deg")?,
        number(block, "/max_longitude_deg")?,
        u32::try_from(at(block, "/rows")?.as_u64().unwrap_or(0))?,
        u32::try_from(at(block, "/columns")?.as_u64().unwrap_or(0))?,
    )?)
}

/// Reads one ground-motion grid.
///
/// The reference package does not emit a per-cell quality array, so every cell
/// is admitted as present. That is faithful: the vector states no absence, and
/// inventing one here would make the golden frames test a fiction rather than
/// the fixture.
fn read_motion(vector: &Value, kind: &str) -> Fallible<GroundMotionGrid> {
    let block = at(vector, "/ground_motion_grids")?
        .as_array()
        .ok_or("ground_motion_grids is not an array")?
        .iter()
        .find(|entry| entry["product_kind"] == kind)
        .ok_or_else(|| format!("no ground-motion grid of kind {kind}"))?;

    let grid = read_grid(at(block, "/grid")?)?;
    let values = floats(block, "/values")?;
    let count = values.len();

    Ok(GroundMotionGrid {
        schema_version: GroundMotionGrid::SCHEMA.to_owned(),
        product_id: text(block, "/product_id")?.to_owned(),
        product_kind: serde_json::from_value(block["product_kind"].clone())?,
        measure: text(block, "/measure")?.to_owned(),
        units: text(block, "/units")?.to_owned(),
        source_revision_id: block["source_revision_id"].as_str().map(str::to_owned),
        grid,
        values,
        sigma_ln: floats(block, "/sigma_ln")?,
        support_count: counts(block, "/support_count")?,
        nearest_observation_km: vec![None; count],
        data_age_s: floats(block, "/data_age_s")?,
        extrapolated: flags(block, "/extrapolated")?,
        quality: vec![CellQuality::Ok; count],
        model_id: text(block, "/model_id")?.to_owned(),
        qualification: text(block, "/qualification")?.to_owned(),
        expiry_time_s: None,
    })
}

fn read_arrival(vector: &Value, phase: &str, representation: &str) -> Fallible<ArrivalField> {
    let block = at(vector, "/arrival_fields")?
        .as_array()
        .ok_or("arrival_fields is not an array")?
        .iter()
        .find(|entry| entry["phase"] == phase && entry["source_representation"] == representation)
        .ok_or_else(|| format!("no {phase} field with representation {representation}"))?;

    let grid = read_grid(at(block, "/grid")?)?;
    let nominal = floats(block, "/nominal_s")?;
    let count = nominal.len();

    Ok(ArrivalField {
        schema_version: ArrivalField::SCHEMA.to_owned(),
        product_id: text(block, "/product_id")?.to_owned(),
        source_revision_id: text(block, "/source_revision_id")?.to_owned(),
        phase: if phase == "P" { Phase::P } else { Phase::S },
        source_representation: representation.to_owned(),
        velocity_model_id: text(block, "/velocity_model_id")?.to_owned(),
        grid,
        earliest_s: floats(block, "/earliest_s")?,
        latest_s: floats(block, "/latest_s")?,
        nominal_s: nominal,
        controlling_patch_id: at(block, "/controlling_patch_id")?
            .as_array()
            .ok_or("controlling_patch_id is not an array")?
            .iter()
            .map(|entry| entry.as_str().map(str::to_owned))
            .collect(),
        extrapolated: vec![false; count],
        evidence_class: text(block, "/evidence_class")?.to_owned(),
    })
}

fn read_patches(vector: &Value) -> Fallible<Vec<FaultPatch>> {
    at(vector, "/rupture_progress/patches")?
        .as_array()
        .ok_or("patches is not an array")?
        .iter()
        .map(|entry| {
            Ok(FaultPatch {
                patch_id: text(entry, "/patch_id")?.to_owned(),
                along_index: u32::try_from(at(entry, "/along_index")?.as_u64().unwrap_or(0))?,
                down_index: u32::try_from(at(entry, "/down_index")?.as_u64().unwrap_or(0))?,
                along_strike_km: 0.0,
                down_dip_km: 0.0,
                center: GeoPoint::new(
                    number(entry, "/latitude_deg")?,
                    number(entry, "/longitude_deg")?,
                    number(entry, "/depth_km")?,
                )?,
                rupture_onset_s: number(entry, "/rupture_onset_s")?,
            })
        })
        .collect()
}

fn read_stations(vector: &Value) -> Fallible<Vec<StationObservation>> {
    at(vector, "/station_observations")?
        .as_array()
        .ok_or("station_observations is not an array")?
        .iter()
        .map(|entry| {
            Ok(StationObservation {
                observation_id: text(entry, "/observation_id")?.to_owned(),
                station_id: text(entry, "/station_id")?.to_owned(),
                location: GeoPoint::new(
                    number(entry, "/latitude_deg")?,
                    number(entry, "/longitude_deg")?,
                    0.0,
                )?,
                measure: text(entry, "/measure")?.to_owned(),
                units: text(entry, "/units")?.to_owned(),
                component: "geometric_mean_horizontal".to_owned(),
                value: number(entry, "/value")?,
                sigma_ln: number(entry, "/sigma_ln")?,
                causality: Causality::Causal,
                data_age_s: number(entry, "/data_age_s")?,
                clipped: entry["clipped"].as_bool().unwrap_or(false),
                quality: text(entry, "/quality")?.to_owned(),
            })
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Scenes
// ---------------------------------------------------------------------------

/// Which layers a golden frame draws.
#[derive(Clone, Copy)]
struct LayerSet {
    name: &'static str,
    field: Option<&'static str>,
    bands: bool,
    rupture: bool,
    fronts: bool,
    stations: bool,
    options: FieldOptions,
}

fn layer_sets() -> Vec<LayerSet> {
    let plain = FieldOptions {
        show_extrapolation: false,
        show_age: false,
        show_support: false,
        ..FieldOptions::default()
    };
    vec![
        LayerSet {
            name: "all",
            field: Some("source_prediction"),
            bands: true,
            rupture: true,
            fronts: true,
            stations: true,
            options: FieldOptions::default(),
        },
        LayerSet {
            name: "field-only",
            field: Some("source_prediction"),
            bands: false,
            rupture: false,
            fronts: false,
            stations: false,
            options: plain,
        },
        LayerSet {
            name: "fronts-only",
            field: None,
            bands: true,
            rupture: true,
            fronts: true,
            stations: false,
            options: plain,
        },
        LayerSet {
            name: "observation-updated",
            field: Some("observation_updated"),
            bands: false,
            rupture: false,
            fronts: false,
            stations: true,
            options: FieldOptions::default(),
        },
    ]
}

fn build_scene(vector: &Value, layers: LayerSet, clock_s: f64) -> Fallible<Scene> {
    let reference_grid = read_grid(at(vector, "/arrival_fields/0/grid")?)?;
    let viewport = Rect::new(0.0, 0.0, coordinate(WIDTH), coordinate(HEIGHT));
    let projection = DisplayTransform::fit_grid(&reference_grid, viewport, 1.0)?;
    let mut scene = Scene::new(WIDTH, HEIGHT, neutral::CANVAS);

    if let Some(kind) = layers.field {
        let motion = read_motion(vector, kind)?;
        push_ground_motion_grid(
            &mut scene,
            &projection,
            &motion,
            Measure::Pga,
            &layers.options,
        );
    }

    let p_field = read_arrival(vector, "P", "rectangular_finite_fault")?;
    let s_field = read_arrival(vector, "S", "rectangular_finite_fault")?;

    if layers.bands {
        for field in [&s_field, &p_field] {
            push_arrival_band(&mut scene, &projection, field, clock_s);
        }
    }
    if layers.rupture {
        push_rupture(&mut scene, &projection, &read_patches(vector)?, clock_s);
    }
    if layers.fronts {
        for field in [&p_field, &s_field] {
            push_arrival_front(&mut scene, &projection, field, clock_s);
        }
    }
    if layers.stations {
        push_stations(
            &mut scene,
            &projection,
            &read_stations(vector)?,
            Some(Measure::Pga),
        );
    }
    Ok(scene)
}

// ---------------------------------------------------------------------------
// Portable pixmap storage
// ---------------------------------------------------------------------------

/// Encodes a frame as binary PPM.
///
/// PPM keeps the crate dependency-free and the references readable by any image
/// viewer, so a reviewer can open one without a decoder written for this
/// project.
fn encode_ppm(frame: &Frame) -> Vec<u8> {
    let mut bytes = format!("P6\n{} {}\n255\n", frame.width(), frame.height()).into_bytes();
    for y in 0..frame.height() {
        for x in 0..frame.width() {
            let pixel = frame.pixel(x, y).unwrap_or(neutral::CANVAS);
            bytes.extend_from_slice(&[pixel.r, pixel.g, pixel.b]);
        }
    }
    bytes
}

fn decode_ppm(bytes: &[u8]) -> Fallible<(u32, u32, Vec<Rgb>)> {
    let text_end = bytes
        .iter()
        .enumerate()
        .filter(|(_, byte)| **byte == b'\n')
        .nth(2)
        .map(|(index, _)| index + 1)
        .ok_or("truncated PPM header")?;
    let header = std::str::from_utf8(&bytes[..text_end])?;
    let mut parts = header.split_ascii_whitespace();
    if parts.next() != Some("P6") {
        return Err("not a binary PPM".into());
    }
    let width: u32 = parts.next().ok_or("no width")?.parse()?;
    let height: u32 = parts.next().ok_or("no height")?.parse()?;

    let body = &bytes[text_end..];
    let expected = (width as usize) * (height as usize) * 3;
    if body.len() != expected {
        return Err(format!("PPM body is {} bytes, expected {expected}", body.len()).into());
    }
    let pixels = body
        .chunks_exact(3)
        .map(|chunk| Rgb::new(chunk[0], chunk[1], chunk[2]))
        .collect();
    Ok((width, height, pixels))
}

/// Rebuilds a frame from stored pixels for comparison.
fn frame_from_ppm(bytes: &[u8]) -> Fallible<Frame> {
    let (width, height, pixels) = decode_ppm(bytes)?;
    let mut scene = Scene::new(width, height, neutral::CANVAS);
    for (index, pixel) in pixels.iter().enumerate() {
        let column = u32::try_from(index % (width as usize))?;
        let row = u32::try_from(index / (width as usize))?;
        let x = coordinate(column);
        let y = coordinate(row);
        scene.push(eew_viz::raster::Command::FilledRect {
            x,
            y,
            width: 1.0,
            height: 1.0,
            colour: *pixel,
            alpha: 1.0,
        });
    }
    Ok(rasterize(&scene))
}

// ---------------------------------------------------------------------------
// The gate
// ---------------------------------------------------------------------------

/// One golden case: a layer set at a replay time.
fn cases() -> Vec<(String, LayerSet, f64)> {
    let sets = layer_sets();
    let all = sets[0];
    let mut cases: Vec<(String, LayerSet, f64)> = Vec::new();

    // The arrival field spans roughly 1.8 to 14.2 seconds, so these times cover
    // before any arrival, both fronts crossing the grid, and after every cell
    // has been reached.
    for clock in [1.0_f64, 3.0, 5.0, 7.5, 20.0] {
        cases.push((format!("all-t{clock:04.1}"), all, clock));
    }
    // Layer variants at one representative instant.
    for set in sets.iter().skip(1) {
        cases.push((format!("{}-t07.5", set.name), *set, 7.5));
    }
    cases
}

fn compare(name: &str, rendered: &Frame) -> Fallible<()> {
    let path = reference_dir().join(format!("{name}.ppm"));

    if updating() {
        fs::create_dir_all(reference_dir())?;
        fs::write(&path, encode_ppm(rendered))?;
        return Ok(());
    }

    let stored = fs::read(&path).map_err(|error| {
        format!(
            "missing reference {}: {error}. Regenerate with \
             UPDATE_GOLDEN_FRAMES=1, but look at the result before committing it.",
            path.display()
        )
    })?;
    let reference = frame_from_ppm(&stored)?;

    let mean = rendered
        .mean_delta_e(&reference)
        .ok_or_else(|| format!("{name}: frame size differs from its reference"))?;
    let worst = rendered
        .max_channel_delta(&reference)
        .ok_or_else(|| format!("{name}: frame size differs from its reference"))?;

    if mean > MEAN_DELTA_E || worst > MAX_CHANNEL_DELTA {
        return Err(format!(
            "{name} differs from its reference: mean dE {mean:.3} (limit {MEAN_DELTA_E}), \
             max channel {worst} (limit {MAX_CHANNEL_DELTA})"
        )
        .into());
    }

    // The rasterizer is deterministic, so anything above zero means something
    // moved even if it stayed inside the perceptual tolerance.
    if rendered.digest() != reference.digest() {
        return Err(format!(
            "{name} is within tolerance (mean dE {mean:.3}, max channel {worst}) but not \
             byte-identical; a deterministic rasterizer should reproduce its reference exactly"
        )
        .into());
    }
    Ok(())
}

#[test]
fn golden_frames_match_their_references() -> Fallible<()> {
    let vector: Value = serde_json::from_str(VECTOR)?;
    for (name, layers, clock) in cases() {
        let scene = build_scene(&vector, layers, clock)?;
        compare(&name, &rasterize(&scene))?;
    }
    Ok(())
}

/// Section 10: the console must be readable without colour, so every encoding
/// is paired with pattern, dash, or shape. A fully desaturated frame is the
/// cheapest check that the pairing survives.
#[test]
fn the_desaturated_frame_matches_its_reference() -> Fallible<()> {
    let vector: Value = serde_json::from_str(VECTOR)?;
    let scene = build_scene(&vector, layer_sets()[0], 7.5)?;
    let colour = rasterize(&scene);

    let mut grey = Scene::new(WIDTH, HEIGHT, neutral::CANVAS.desaturate(1.0));
    for y in 0..colour.height() {
        for x in 0..colour.width() {
            let pixel = colour.pixel(x, y).unwrap_or(neutral::CANVAS);
            grey.push(eew_viz::raster::Command::FilledRect {
                x: coordinate(x),
                y: coordinate(y),
                width: 1.0,
                height: 1.0,
                colour: pixel.desaturate(1.0),
                alpha: 1.0,
            });
        }
    }
    compare("all-t07.5-desaturated", &rasterize(&grey))
}

/// The P and S fronts must stay distinguishable with no colour at all. P is
/// solid and S is dashed, so in grayscale the two still differ in pattern.
#[test]
fn the_two_fronts_remain_distinct_without_colour() -> Fallible<()> {
    let vector: Value = serde_json::from_str(VECTOR)?;

    let render_one = |phase: &str| -> Fallible<Frame> {
        let grid = read_grid(at(&vector, "/arrival_fields/0/grid")?)?;
        let viewport = Rect::new(0.0, 0.0, coordinate(WIDTH), coordinate(HEIGHT));
        let projection = DisplayTransform::fit_grid(&grid, viewport, 1.0)?;
        let field = read_arrival(&vector, phase, "rectangular_finite_fault")?;
        let mut scene = Scene::new(WIDTH, HEIGHT, neutral::CANVAS);
        // Both fronts drawn at the same level, so only the styling differs.
        push_arrival_front(&mut scene, &projection, &field, 6.0);
        Ok(rasterize(&scene))
    };

    let p = render_one("P")?;
    let s = render_one("S")?;

    // Measured on the *stroke*, in grayscale, as run lengths.
    //
    // This test previously compared total painted pixels, and it passed for the
    // whole time the P front was broken: casing pixels count as painted, so a
    // solid front chopped into pieces by its neighbours' casing still painted
    // about as many pixels as before. What a reader without colour actually
    // uses is the structure of the line — long unbroken strokes versus short
    // ones — so that is what is measured.
    let longest_stroke_run = |frame: &Frame| -> usize {
        let mut longest = 0_usize;
        for y in 0..frame.height() {
            let mut run = 0_usize;
            for x in 0..frame.width() {
                // Fully desaturated, so only lightness remains. The casing is
                // canvas-dark and the stroke is bright; the threshold sits
                // between them and near neither.
                let bright = frame
                    .pixel(x, y)
                    .is_some_and(|pixel| eew_viz::color::lightness(pixel.desaturate(1.0)) > 40.0);
                if bright {
                    run += 1;
                    longest = longest.max(run);
                } else {
                    run = 0;
                }
            }
        }
        longest
    };

    let p_run = longest_stroke_run(&p);
    let s_run = longest_stroke_run(&s);
    assert!(p_run > 0 && s_run > 0, "both fronts must draw a stroke");
    assert!(
        p_run >= s_run * 2,
        "in grayscale the solid P front must read as a longer unbroken stroke          than the dashed S front: P {p_run} px, S {s_run} px"
    );
    // And the dash must remain a dash: an S run as long as the frame would mean
    // the pattern had been dropped.
    assert!(
        s_run < 24,
        "the S front's longest unbroken run is {s_run} px, which is not a dash"
    );

    Ok(())
}

/// Rupture progress is hard to judge by eye on a small frame, so it is
/// asserted instead. The frozen vector ruptures 6 of 120 patches by one second
/// and all 120 by twenty, and a ruptured patch is drawn near-opaque while an
/// unruptured one is nearly transparent, so the painted area must grow.
#[test]
fn rupture_progresses_with_the_clock() -> Fallible<()> {
    let vector: Value = serde_json::from_str(VECTOR)?;
    let grid = read_grid(at(&vector, "/arrival_fields/0/grid")?)?;
    let viewport = Rect::new(0.0, 0.0, coordinate(WIDTH), coordinate(HEIGHT));
    let projection = DisplayTransform::fit_grid(&grid, viewport, 1.0)?;
    let patches = read_patches(&vector)?;

    // Rupture alone on the bare canvas, so nothing else contributes pixels.
    let strongly_painted = |clock: f64| -> Fallible<usize> {
        let mut scene = Scene::new(WIDTH, HEIGHT, neutral::CANVAS);
        push_rupture(&mut scene, &projection, &patches, clock);
        let frame = rasterize(&scene);
        Ok((0..frame.height())
            .flat_map(|y| (0..frame.width()).map(move |x| (x, y)))
            .filter(|(x, y)| {
                frame.pixel(*x, *y).is_some_and(|pixel| {
                    // A near-opaque rupture mark, as distinct from the faint
                    // outline an unruptured patch leaves.
                    eew_viz::color::delta_e76(pixel, eew_viz::tokens::map::RUPTURE) < 8.0
                })
            })
            .count())
    };

    let early = strongly_painted(1.0)?;
    let middle = strongly_painted(5.0)?;
    let late = strongly_painted(20.0)?;

    assert!(early > 0, "some patches have ruptured by one second");
    assert!(
        middle > early && late > middle,
        "ruptured area must grow: {early} then {middle} then {late}"
    );
    Ok(())
}

/// A reference that is not byte-stable would make every later comparison
/// meaningless, so the encoder and decoder are checked against each other.
#[test]
fn pixmap_encoding_round_trips() -> Fallible<()> {
    let vector: Value = serde_json::from_str(VECTOR)?;
    let frame = rasterize(&build_scene(&vector, layer_sets()[0], 5.0)?);
    let restored = frame_from_ppm(&encode_ppm(&frame))?;
    assert_eq!(frame.digest(), restored.digest());
    assert_eq!(frame.mean_delta_e(&restored), Some(0.0));
    Ok(())
}

/// The frames must come from the frozen vector this repository actually
/// commits, not from a copy that has drifted.
#[test]
fn the_vector_under_test_is_the_committed_one() -> Fallible<()> {
    let vector: Value = serde_json::from_str(VECTOR)?;
    assert_eq!(
        text(&vector, "/canonical_sha256")?,
        "9faaecccc71eae7a4ed06fb97a20c3e2563fd53a3cabc155f40880b15adb8b66"
    );
    Ok(())
}

/// The human-readable corpus manifest is provenance, not decoration. Keep its
/// byte counts and hashes tied to the frames a reviewer actually opens so a
/// deliberate golden refresh cannot leave a plausible but stale inventory.
#[test]
fn the_manifest_inventories_the_exact_committed_frames() -> Fallible<()> {
    let manifest: Value = serde_json::from_str(GOLDEN_MANIFEST)?;
    let entries = at(&manifest, "/frames")?
        .as_object()
        .ok_or("manifest frames is not an object")?;
    for (name, entry) in entries {
        let bytes = fs::read(reference_dir().join(name))?;
        assert_eq!(
            entry["bytes"].as_u64(),
            Some(u64::try_from(bytes.len())?),
            "byte count drift for {name}"
        );
        assert_eq!(
            entry["sha256"].as_str(),
            Some(sha256(&bytes).as_str()),
            "SHA-256 drift for {name}"
        );
    }
    assert_eq!(entries.len(), cases().len() + 1, "manifest frame set drift");
    Ok(())
}
