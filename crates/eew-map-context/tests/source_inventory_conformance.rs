use eew_map_context::{
    CONTEXT_SOURCE_INVENTORY_SCHEMA, ContextSourceAdmissionPolicy, ContextSourceBuildIdentity,
    ContextSourceIdentity, ContextSourceLimits, SOURCE_INVENTORY_RECEIPT_SCHEMA,
    admit_context_source_inventory,
};

const INVENTORY: &[u8] =
    include_bytes!("../../../assets/map-context/natural-earth-v5.1.2/source-inventory.json");
const INVENTORY_SHA256: &str = "85fbf5ab8e96ddb2f49c9acce1dad8d35b7c9b1a59a52709ae22ce8042b67cf0";
const SOURCE_SNAPSHOT_SHA256: &str =
    "5df79026a0156aa7fbef76eeaa920eb9f04d509d3b2b417499e5dc6de0d4e2ee";

fn policy() -> Result<ContextSourceAdmissionPolicy, Box<dyn std::error::Error>> {
    let source = ContextSourceIdentity::new(
        "natural-earth-110m-v5.1.2",
        INVENTORY_SHA256,
        "natural-earth-vector",
        "v5.1.2",
        "f1890d9f152c896d250a77557a5751a93d494776",
        "LicenseRef-Natural-Earth-Public-Domain",
        SOURCE_SNAPSHOT_SHA256,
    )?;
    let build =
        ContextSourceBuildIdentity::new("eew.context.quantized-json", 1, "eew.context.muted", 1)?;
    let limits = ContextSourceLimits::new(16 * 1024, 8, 1024 * 1024, 2 * 1024 * 1024)?;
    Ok(ContextSourceAdmissionPolicy::new(source, build, limits))
}

#[test]
fn pinned_natural_earth_inventory_is_exact_and_admitted() -> Result<(), Box<dyn std::error::Error>>
{
    let admitted = admit_context_source_inventory(INVENTORY, &policy()?)?;
    assert_eq!(
        admitted.inventory().schema_version,
        CONTEXT_SOURCE_INVENTORY_SCHEMA
    );
    assert_eq!(
        admitted.receipt().schema_version,
        SOURCE_INVENTORY_RECEIPT_SCHEMA
    );
    assert_eq!(admitted.receipt().inventory_sha256, INVENTORY_SHA256);
    assert_eq!(
        admitted.receipt().source_snapshot_sha256,
        SOURCE_SNAPSHOT_SHA256
    );
    assert_eq!(admitted.receipt().artifact_count, 6);
    assert_eq!(admitted.receipt().data_artifact_count, 5);
    assert_eq!(admitted.receipt().total_artifact_bytes, 825_432);
    assert_eq!(
        admitted.receipt().license_expression,
        "LicenseRef-Natural-Earth-Public-Domain"
    );
    assert!(!admitted.receipt().network_access);
    Ok(())
}
