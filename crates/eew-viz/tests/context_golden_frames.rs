//! Exact on/off regression references for the bundled GIS-1 context.
//!
//! The committed reference is a compact manifest of exact frame and label-
//! layout hashes. Reviewable PPM files are generated under `target/`, not
//! committed as a second Natural Earth-derived payload. Regenerate them with:
//!
//! ```text
//! UPDATE_CONTEXT_GOLDEN_FRAMES=1 cargo test -p eew-viz --test context_golden_frames
//! ```
//!
//! The context-off case is a byte-exact bare canvas. Existing scientific
//! golden frames remain separately committed and unchanged.

use std::{error::Error, fs, path::PathBuf};

use eew_map_context::{
    ContextAdmissionLimits, ContextAdmissionPolicy, DecodedQuantizedContextPackage,
    admit_context_manifest, decode_quantized_context_package, verify_context_package_bytes,
    verify_context_style_bytes,
};
use eew_products::grid::Grid;
use eew_viz::{
    camera::DisplayTransform,
    context::{ContextLabel, ContextRenderLimits, render_context},
    layout::Rect,
    raster::{Frame, Scene, rasterize},
    tokens::neutral,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

type Fallible<T> = Result<T, Box<dyn Error>>;

const WIDTH: u32 = 480;
const HEIGHT: u32 = 320;
const MANIFEST_BYTES: &[u8] =
    include_bytes!("../../../assets/map-context/natural-earth-v5.1.2/manifest-v1.json");
const STYLE_BYTES: &[u8] =
    include_bytes!("../../../assets/map-context/natural-earth-v5.1.2/style-v1.json");
const PACKAGE_BYTES: &[u8] =
    include_bytes!("../../../assets/map-context/natural-earth-v5.1.2/context-v1.json");
const GOLDEN_MANIFEST: &str =
    include_str!("../../../tests/fixtures/map-context-render/v1/manifest.json");

#[expect(
    clippy::cast_precision_loss,
    reason = "the fixed review dimensions are exactly representable in f32"
)]
fn coordinate(value: u32) -> f32 {
    value as f32
}

fn decoded() -> Fallible<DecodedQuantizedContextPackage> {
    let limits = ContextAdmissionLimits::new(
        MANIFEST_BYTES.len(),
        417_285,
        417_285,
        859,
        14_087,
        243,
        417_285,
    )?;
    let policy = ContextAdmissionPolicy::new(
        "eew.context.quantized-json",
        1,
        "eew.context.muted",
        1,
        limits,
    )?;
    let admitted = admit_context_manifest(MANIFEST_BYTES, &policy)?;
    let _style = verify_context_style_bytes(&admitted, STYLE_BYTES)?;
    let verified = verify_context_package_bytes(&admitted, PACKAGE_BYTES)?;
    Ok(decode_quantized_context_package(&verified)?)
}

fn transform() -> Fallible<DisplayTransform> {
    // A review extent wide enough to show ocean, land, coastlines, classed
    // boundaries, and multiple place candidates in one deterministic frame.
    let grid = Grid::new(
        "western-north-america-context-review",
        25.0,
        55.0,
        -135.0,
        -95.0,
        30,
        40,
    )?;
    Ok(DisplayTransform::fit_grid(
        &grid,
        Rect::new(0.0, 0.0, coordinate(WIDTH), coordinate(HEIGHT)),
        1.0,
    )?)
}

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

fn sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn label_layout_sha256(labels: &[ContextLabel]) -> Fallible<String> {
    let mut framed = b"eew.context.label-layout/1\0".to_vec();
    for label in labels {
        framed.extend_from_slice(&label.source_feature_index.to_be_bytes());
        let text = label.text.as_bytes();
        framed.extend_from_slice(&u32::try_from(text.len())?.to_be_bytes());
        framed.extend_from_slice(text);
        for value in [
            label.anchor.x,
            label.anchor.y,
            label.bounds.x,
            label.bounds.y,
            label.bounds.width,
            label.bounds.height,
        ] {
            framed.extend_from_slice(&value.to_bits().to_be_bytes());
        }
    }
    Ok(sha256(&framed))
}

fn actual() -> Fallible<(Value, Vec<u8>, Vec<u8>)> {
    let decoded = decoded()?;
    let rendered = render_context(
        &decoded,
        transform()?,
        WIDTH,
        HEIGHT,
        &[],
        ContextRenderLimits::default(),
    )?;
    let on = rasterize(rendered.scene());
    let off = rasterize(&Scene::new(WIDTH, HEIGHT, neutral::CANVAS));
    let on_ppm = encode_ppm(&on);
    let off_ppm = encode_ppm(&off);
    let receipt = rendered.receipt();
    let value = json!({
        "context_off": {
            "frame_digest_fnv1a64": format!("{:016x}", off.digest()),
            "ppm_bytes": off_ppm.len(),
            "ppm_sha256": sha256(&off_ppm),
        },
        "context_on": {
            "effective_zoom_milli": receipt.effective_zoom_milli,
            "eligible_labels": receipt.eligible_labels,
            "frame_digest_fnv1a64": format!("{:016x}", on.digest()),
            "label_layout_sha256": label_layout_sha256(rendered.labels())?,
            "ppm_bytes": on_ppm.len(),
            "ppm_sha256": sha256(&on_ppm),
            "render_commands": receipt.commands,
            "visible_geometry_parts": receipt.visible_geometry_parts,
            "visible_labels": receipt.visible_labels,
        }
    });
    Ok((value, on_ppm, off_ppm))
}

fn review_directory() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/context-render-review")
}

fn update_requested() -> bool {
    std::env::var("UPDATE_CONTEXT_GOLDEN_FRAMES").is_ok_and(|value| value == "1")
}

#[test]
fn context_on_and_off_match_exact_golden_references() -> Fallible<()> {
    let (actual, on_ppm, off_ppm) = actual()?;
    if update_requested() {
        let directory = review_directory();
        fs::create_dir_all(&directory)?;
        fs::write(directory.join("context-on.ppm"), on_ppm)?;
        fs::write(directory.join("context-off.ppm"), off_ppm)?;
        fs::write(
            directory.join("actual.json"),
            serde_json::to_vec_pretty(&actual)?,
        )?;
        return Ok(());
    }

    let expected: Value = serde_json::from_str(GOLDEN_MANIFEST)?;
    assert_eq!(actual, expected["goldens"]);
    Ok(())
}

#[test]
fn the_golden_manifest_names_the_exact_admitted_lineage() -> Fallible<()> {
    let manifest: Value = serde_json::from_str(GOLDEN_MANIFEST)?;
    assert_eq!(
        manifest["package_sha256"],
        "245164375c795425ec7e439a6377e85f44bba9a7e8deca3b7b6f422fbb2c6bc7"
    );
    assert_eq!(
        manifest["style_sha256"],
        "d4abec7a09b4772b4eac7b683b19efe296415eed3e4c6c06b0230b606f28baab"
    );
    assert_eq!(manifest["frame_width"], WIDTH);
    assert_eq!(manifest["frame_height"], HEIGHT);
    assert_eq!(manifest["network_access"], false);
    Ok(())
}
