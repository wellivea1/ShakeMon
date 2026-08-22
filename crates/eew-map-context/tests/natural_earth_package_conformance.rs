use std::collections::BTreeMap;

use eew_map_context::{
    ContextAdmissionError, ContextAdmissionLimits, ContextAdmissionPolicy,
    QUANTIZED_CONTEXT_DECODE_RECEIPT_SCHEMA, QUANTIZED_CONTEXT_PACKAGE_SCHEMA,
    admit_context_manifest, decode_quantized_context_package, verify_context_package_bytes,
    verify_context_style_bytes,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const RECIPE: &[u8] =
    include_bytes!("../../../assets/map-context/natural-earth-v5.1.2/build-recipe-v1.json");
const STYLE: &[u8] =
    include_bytes!("../../../assets/map-context/natural-earth-v5.1.2/style-v1.json");
const MANIFEST: &[u8] =
    include_bytes!("../../../assets/map-context/natural-earth-v5.1.2/manifest-v1.json");
const PACKAGE: &[u8] =
    include_bytes!("../../../assets/map-context/natural-earth-v5.1.2/context-v1.json");

const RECIPE_SHA256: &str = "82ae8a25b5dcbbbbda5bb6b73e16378fc1c81ec68e9a7bc83fcbe0931862c6c5";
const STYLE_SHA256: &str = "d4abec7a09b4772b4eac7b683b19efe296415eed3e4c6c06b0230b606f28baab";
const MANIFEST_SHA256: &str = "726bbfd54c0d94b637ed8050ad4db024a9b8ac901dc5ddf679290190949d7ba2";
const PACKAGE_SHA256: &str = "245164375c795425ec7e439a6377e85f44bba9a7e8deca3b7b6f422fbb2c6bc7";

fn exact_policy() -> Result<ContextAdmissionPolicy, ContextAdmissionError> {
    let limits =
        ContextAdmissionLimits::new(MANIFEST.len(), 417_285, 417_285, 859, 14_087, 243, 417_285)?;
    ContextAdmissionPolicy::new(
        "eew.context.quantized-json",
        1,
        "eew.context.muted",
        1,
        limits,
    )
}

fn mutation_policy() -> Result<ContextAdmissionPolicy, ContextAdmissionError> {
    let limits = ContextAdmissionLimits::new(
        64 * 1024,
        2 * 1024 * 1024,
        2 * 1024 * 1024,
        2_000,
        50_000,
        1_000,
        2 * 1024 * 1024,
    )?;
    ContextAdmissionPolicy::new(
        "eew.context.quantized-json",
        1,
        "eew.context.muted",
        1,
        limits,
    )
}

fn sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

#[test]
fn bundled_natural_earth_package_is_exact_bounded_and_canonically_decoded()
-> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(sha256(RECIPE), RECIPE_SHA256);
    assert_eq!(sha256(STYLE), STYLE_SHA256);
    assert_eq!(sha256(MANIFEST), MANIFEST_SHA256);
    assert_eq!(sha256(PACKAGE), PACKAGE_SHA256);
    assert_eq!(MANIFEST.len(), 5_067);
    assert_eq!(PACKAGE.len(), 417_285);

    let admitted = admit_context_manifest(MANIFEST, &exact_policy()?)?;
    let verified_style = verify_context_style_bytes(&admitted, STYLE)?;
    assert_eq!(verified_style.bytes(), STYLE);
    let verified = verify_context_package_bytes(&admitted, PACKAGE)?;
    let decoded = decode_quantized_context_package(&verified)?;
    let receipt = decoded.receipt();
    assert_eq!(
        receipt.schema_version,
        QUANTIZED_CONTEXT_DECODE_RECEIPT_SCHEMA
    );
    assert_eq!(
        decoded.package().schema_version,
        QUANTIZED_CONTEXT_PACKAGE_SCHEMA
    );
    assert_eq!(receipt.package_sha256, PACKAGE_SHA256);
    assert_eq!(receipt.package_bytes, 417_285);
    assert_eq!(receipt.features, 859);
    assert_eq!(receipt.points, 14_087);
    assert_eq!(receipt.label_candidates, 243);
    assert_eq!(receipt.west_longitude_microdegrees, -180_000_000);
    assert_eq!(receipt.south_latitude_microdegrees, -90_000_000);
    assert_eq!(receipt.east_longitude_microdegrees, 180_000_000);
    assert_eq!(receipt.north_latitude_microdegrees, 83_645_130);
    assert!(!receipt.network_access);
    assert_eq!(serde_json::to_vec(decoded.package())?, PACKAGE);

    let resources = admitted.manifest().resources;
    assert_eq!(resources.max_package_bytes, 417_285);
    assert_eq!(resources.max_decompressed_bytes, 417_285);
    assert_eq!(resources.max_features, 859);
    assert_eq!(resources.max_points, 14_087);
    assert_eq!(resources.max_label_candidates, 243);
    assert_eq!(resources.max_storage_bytes, 417_285);
    assert_eq!(resources.max_network_requests, 0);
    assert_eq!(resources.max_network_bytes, 0);

    let boundaries = decoded
        .package()
        .layers
        .iter()
        .find(|layer| layer.id == "admin-boundaries")
        .expect("boundary layer");
    let mut class_counts = BTreeMap::new();
    for feature in &boundaries.features {
        let class = feature
            .attributes
            .get("FEATURECLA")
            .and_then(Value::as_str)
            .expect("admitted boundary class");
        *class_counts.entry(class).or_insert(0_u64) += 1;
    }
    assert_eq!(
        class_counts.get("International boundary (verify)"),
        Some(&300)
    );
    assert_eq!(class_counts.get("Claim boundary"), Some(&1));
    assert_eq!(class_counts.get("Disputed (please verify)"), Some(&17));
    assert_eq!(class_counts.get("Indefinite (please verify)"), Some(&5));
    assert_eq!(class_counts.get("Indeterminant frontier"), Some(&1));
    assert_eq!(
        class_counts.get("Line of control (please verify)"),
        Some(&7)
    );
    Ok(())
}

#[test]
fn style_substitution_is_refused_before_renderer_interpretation()
-> Result<(), Box<dyn std::error::Error>> {
    let admitted = admit_context_manifest(MANIFEST, &exact_policy()?)?;
    let mut substituted = STYLE.to_vec();
    substituted[0] ^= 1;
    let error = verify_context_style_bytes(&admitted, &substituted)
        .expect_err("a substituted style must not be trusted");
    assert!(matches!(
        error,
        ContextAdmissionError::StyleHashMismatch { .. }
    ));
    Ok(())
}

#[test]
fn semantic_corruption_is_refused_even_when_a_manifest_hashes_the_changed_bytes()
-> Result<(), Box<dyn std::error::Error>> {
    let mut count_drift: Value = serde_json::from_slice(PACKAGE)?;
    count_drift["counts"]["points"] = json!(14_086);
    assert!(decode_rehashed(count_drift).is_err());

    let mut skipped_index: Value = serde_json::from_slice(PACKAGE)?;
    skipped_index["layers"][0]["features"][1]["source_feature_index"] = json!(9);
    assert!(decode_rehashed(skipped_index).is_err());

    let mut out_of_bounds: Value = serde_json::from_slice(PACKAGE)?;
    out_of_bounds["layers"][0]["features"][0]["geometry"]["coordinates"][0][0][0] =
        json!(180_000_001);
    assert!(decode_rehashed(out_of_bounds).is_err());

    let mut open_ring: Value = serde_json::from_slice(PACKAGE)?;
    open_ring["layers"][0]["features"][0]["geometry"]["coordinates"][0]
        .as_array_mut()
        .expect("first polygon ring")
        .pop();
    assert!(decode_rehashed(open_ring).is_err());

    let mut third_coordinate: Value = serde_json::from_slice(PACKAGE)?;
    third_coordinate["layers"][4]["features"][0]["geometry"]["coordinates"] = json!([1, 2, 3]);
    assert!(decode_rehashed(third_coordinate).is_err());

    let mut unknown_field: Value = serde_json::from_slice(PACKAGE)?;
    unknown_field
        .as_object_mut()
        .expect("package object")
        .insert("future_field".to_owned(), json!(true));
    assert!(decode_rehashed(unknown_field).is_err());
    Ok(())
}

fn decode_rehashed(package: Value) -> Result<(), Box<dyn std::error::Error>> {
    let package_bytes = serde_json::to_vec(&package)?;
    let mut manifest: Value = serde_json::from_slice(MANIFEST)?;
    let package_len = u64::try_from(package_bytes.len())?;
    manifest["package"]["bytes"] = json!(package_len);
    manifest["package"]["sha256"] = json!(sha256(&package_bytes));
    manifest["resources"]["max_package_bytes"] = json!(package_len);
    manifest["resources"]["max_decompressed_bytes"] = json!(package_len);
    manifest["resources"]["max_storage_bytes"] = json!(package_len);
    manifest["resources"]["max_features"] = json!(2_000);
    manifest["resources"]["max_points"] = json!(50_000);
    manifest["resources"]["max_label_candidates"] = json!(1_000);
    let manifest_bytes = serde_json::to_vec(&manifest)?;
    let admitted = admit_context_manifest(&manifest_bytes, &mutation_policy()?)?;
    let verified = verify_context_package_bytes(&admitted, &package_bytes)?;
    decode_quantized_context_package(&verified)?;
    Ok(())
}
