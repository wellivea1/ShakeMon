use eew_map_context::{
    ADMISSION_RECEIPT_SCHEMA, CONTEXT_MANIFEST_SCHEMA, ContextAdmissionLimits,
    ContextAdmissionPolicy, admit_context_manifest,
};

const VECTOR: &[u8] = include_bytes!("../../../tests/fixtures/map-context/v1/manifest.json");
const VECTOR_SHA256: &str = "98e12f0107f25c56efc03027bab8ff0f9a39d8c483c6a8979aab0f5d25d245d2";

fn policy() -> Result<ContextAdmissionPolicy, Box<dyn std::error::Error>> {
    let limits = ContextAdmissionLimits::new(
        16 * 1024,
        2 * 1024 * 1024,
        8 * 1024 * 1024,
        20_000,
        200_000,
        5_000,
        4 * 1024 * 1024,
    )?;
    Ok(ContextAdmissionPolicy::new(
        "fixture.context",
        1,
        "fixture.muted",
        1,
        limits,
    )?)
}

#[test]
fn the_committed_vector_is_exact_and_fully_admitted() -> Result<(), Box<dyn std::error::Error>> {
    let admitted = admit_context_manifest(VECTOR, &policy()?)?;
    assert_eq!(admitted.manifest().schema_version, CONTEXT_MANIFEST_SCHEMA);
    assert_eq!(admitted.manifest().manifest_id, "fixture.context.regional");
    assert_eq!(admitted.receipt().schema_version, ADMISSION_RECEIPT_SCHEMA);
    assert_eq!(admitted.receipt().manifest_sha256, VECTOR_SHA256);
    assert_eq!(admitted.receipt().layer_count, 2);
    assert!(!admitted.receipt().network_access);
    assert_eq!(
        admitted.manifest().source.rights.license_expression,
        "LicenseRef-Project-Synthetic"
    );
    Ok(())
}
