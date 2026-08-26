use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fs,
    path::{Component, Path, PathBuf},
};

use eew_domain::{
    EndpointId, ProviderId, ServerReceiptTimestamp, TransportSessionId, UtcTimestamp,
};
use eew_ingest::{
    StationXmlError, StationXmlLimits, StationXmlSnapshotProvenance, admit_stationxml,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};

const MANIFEST_SCHEMA: &str = "eew.stationxml-xsd-fixture-manifest/1";
const MANIFEST_IDENTITY: &str = "eew-reference/stationxml-xsd-fixtures/1";
const REFERENCE_SCHEMA: &str = "eew.stationxml-xsd-reference/1";
const REFERENCE_IDENTITY: &str = "eew-reference/stationxml-xsd-lxml/1";
const EVIDENCE_CLASS: &str = "registered_project_authored_synthetic_fault_injection";
const FDSN_SCHEMA_SHA256: &str = "5d5ce5e6fd26510f87a15bce194894bfaacd3e38a8d04ee26123e8a07da56096";
const FDSN_SCHEMA_BYTES: u64 = 86_162;
const QUALIFICATION: &str = "project-authored offline StationXML grammar and production \
semantic-boundary evidence only; not provider metadata, scientific calibration, live retrieval, \
latency, warning, or operational qualification";

#[derive(Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct SchemaReference {
    standard: String,
    version: String,
    release_date: String,
    official_url: String,
    repository: String,
    git_tag: String,
    git_commit: String,
    git_blob_sha1: String,
    bytes: u64,
    sha256: String,
    license_expression: String,
    redistribution_allowed: String,
    schema_bytes_committed: bool,
    caller_supplied_path_required: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ValidatorContract {
    implementation: String,
    version: String,
    engine: String,
    network_access: bool,
    dtd_loading: bool,
    entity_resolution: bool,
    recovery: bool,
    huge_tree: bool,
    diagnostic_text_retained: bool,
    production_dependency: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Bounds {
    maximum_manifest_bytes: u64,
    maximum_reference_bytes: u64,
    maximum_cases: usize,
    maximum_case_bytes: u64,
    maximum_total_case_bytes: u64,
    maximum_diagnostics_per_case: usize,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestCase {
    case_id: String,
    relative_path: String,
    bytes: u64,
    sha256: String,
    mutation_class: String,
    registered_xsd_valid: bool,
    registered_semantic_admitted: bool,
    registered_semantic_category: Option<String>,
    stricter_policy_basis: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema_version: String,
    fixture_identity: String,
    evidence_class: String,
    qualification: String,
    schema_reference: SchemaReference,
    validator_contract: ValidatorContract,
    bounds: Bounds,
    cases: Vec<ManifestCase>,
    network_access: bool,
    provider_data: bool,
    external_schema_bytes_committed: bool,
    warning_capability: bool,
    deterministic_summary_sha256: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReferenceValidator {
    implementation: String,
    version: String,
    engine: String,
    network_access: bool,
    diagnostic_text_retained: bool,
    production_dependency: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReferenceCase {
    case_id: String,
    fixture_bytes: u64,
    fixture_sha256: String,
    xsd_valid: bool,
    registered_semantic_admitted: bool,
    registered_semantic_category: Option<String>,
    stricter_policy_basis: Option<String>,
    quadrant: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Quadrants {
    xsd_valid_semantic_admitted: usize,
    xsd_valid_semantic_rejected: usize,
    xsd_invalid_semantic_rejected: usize,
    xsd_invalid_semantic_admitted: usize,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Aggregate {
    case_count: usize,
    quadrants: Quadrants,
    all_registered_xsd_verdicts_match: bool,
    xsd_invalid_semantic_admitted_count: usize,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClaimLimits {
    provider_metadata_correctness: bool,
    inventory_completeness: bool,
    response_calibration: bool,
    live_retrieval: bool,
    latency_performance: bool,
    scientific_performance: bool,
    warning_capability: bool,
    operational_qualification: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Reference {
    schema_version: String,
    reference_identity: String,
    evidence_class: String,
    qualification: String,
    schema_reference: SchemaReference,
    fixture_manifest_sha256: String,
    validator: ReferenceValidator,
    cases: Vec<ReferenceCase>,
    aggregate: Aggregate,
    claim_limits: ClaimLimits,
    network_access: bool,
    provider_data: bool,
    schema_bytes_committed: bool,
    deterministic_summary_sha256: String,
}

fn fixture_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/stationxml-xsd-reference/v1")
}

fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn provenance() -> Result<StationXmlSnapshotProvenance, Box<dyn Error>> {
    Ok(StationXmlSnapshotProvenance::new(
        ProviderId::new("project-authored-xsd-fixture")?,
        EndpointId::new("offline-reference")?,
        TransportSessionId::new("stationxml-xsd-reference-v1")?,
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_788_739_200_000_000_000)?),
        "https://fixture.invalid/fdsnws/station/1/query",
    )?)
}

fn error_category(error: &StationXmlError) -> &'static str {
    match error {
        StationXmlError::Empty => "empty",
        StationXmlError::DocumentTooLarge { .. } => "document_too_large",
        StationXmlError::InvalidUtf8 => "invalid_utf8",
        StationXmlError::ProhibitedConstruct { .. } => "prohibited_construct",
        StationXmlError::InvalidXmlSyntax { .. } => "invalid_xml_syntax",
        StationXmlError::InvalidRoot { .. } => "invalid_root",
        StationXmlError::LimitExceeded { .. } => "limit_exceeded",
        StationXmlError::InvalidTimestamp { .. } => "invalid_timestamp",
        StationXmlError::DecoderPanicked => "decoder_panicked",
        StationXmlError::DecoderRejected { .. } => "decoder_rejected",
        StationXmlError::DecoderMismatch { .. } => "decoder_mismatch",
        StationXmlError::InvalidMetadata { .. } => "invalid_metadata",
        StationXmlError::OverlappingEpoch { .. } => "overlapping_epoch",
        StationXmlError::InvalidProvenance { .. } => "invalid_provenance",
        StationXmlError::InvalidLimits { .. } => "invalid_limits",
    }
}

fn collect_files(
    root: &Path,
    current: &Path,
    files: &mut BTreeSet<String>,
) -> Result<(), Box<dyn Error>> {
    for entry in fs::read_dir(current)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        assert!(
            !kind.is_symlink(),
            "fixture package must not contain symlinks"
        );
        let path = entry.path();
        if kind.is_dir() {
            collect_files(root, &path, files)?;
        } else {
            assert!(kind.is_file(), "fixture package entry must be a file");
            files.insert(
                path.strip_prefix(root)?
                    .to_string_lossy()
                    .replace('\\', "/"),
            );
        }
    }
    Ok(())
}

fn assert_schema_reference(reference: &SchemaReference) {
    assert_eq!(reference.standard, "FDSN StationXML");
    assert_eq!(reference.version, "1.2");
    assert_eq!(reference.release_date, "2022-02-25");
    assert_eq!(
        reference.official_url,
        "https://www.fdsn.org/xml/station/fdsn-station-1.2.xsd"
    );
    assert_eq!(reference.repository, "https://github.com/FDSN/StationXML");
    assert_eq!(reference.git_tag, "v1.2");
    assert_eq!(
        reference.git_commit,
        "0f948e2a665e183ad2171e0c0efa8daa84e0b0dd"
    );
    assert_eq!(
        reference.git_blob_sha1,
        "38778f825dd2b390176e047af9420265885c4d5d"
    );
    assert_eq!(reference.bytes, FDSN_SCHEMA_BYTES);
    assert_eq!(reference.sha256, FDSN_SCHEMA_SHA256);
    assert_eq!(reference.license_expression, "UNKNOWN");
    assert_eq!(reference.redistribution_allowed, "unknown");
    assert!(!reference.schema_bytes_committed);
    assert!(reference.caller_supplied_path_required);
}

#[test]
fn committed_xsd_reference_crosschecks_the_production_semantic_boundary()
-> Result<(), Box<dyn Error>> {
    let root = fixture_root();
    let manifest_bytes = fs::read(root.join("manifest.json"))?;
    let reference_bytes = fs::read(root.join("reference.json"))?;
    let manifest: Manifest = serde_json::from_slice(&manifest_bytes)?;
    let reference: Reference = serde_json::from_slice(&reference_bytes)?;

    assert_eq!(manifest.schema_version, MANIFEST_SCHEMA);
    assert_eq!(manifest.fixture_identity, MANIFEST_IDENTITY);
    assert_eq!(manifest.evidence_class, EVIDENCE_CLASS);
    assert_eq!(manifest.qualification, QUALIFICATION);
    assert_schema_reference(&manifest.schema_reference);
    assert_eq!(reference.schema_version, REFERENCE_SCHEMA);
    assert_eq!(reference.reference_identity, REFERENCE_IDENTITY);
    assert_eq!(reference.evidence_class, EVIDENCE_CLASS);
    assert_eq!(reference.qualification, QUALIFICATION);
    assert_eq!(reference.schema_reference, manifest.schema_reference);
    assert_eq!(reference.fixture_manifest_sha256, sha256(&manifest_bytes));
    assert_eq!(manifest.validator_contract.implementation, "lxml");
    assert_eq!(manifest.validator_contract.version, "6.1.2");
    assert_eq!(manifest.validator_contract.engine, "libxml2_xsd_1_0");
    assert!(!manifest.validator_contract.network_access);
    assert!(!manifest.validator_contract.dtd_loading);
    assert!(!manifest.validator_contract.entity_resolution);
    assert!(!manifest.validator_contract.recovery);
    assert!(!manifest.validator_contract.huge_tree);
    assert!(!manifest.validator_contract.diagnostic_text_retained);
    assert!(!manifest.validator_contract.production_dependency);
    assert_eq!(reference.validator.implementation, "lxml");
    assert_eq!(reference.validator.version, "6.1.2");
    assert_eq!(reference.validator.engine, "libxml2_xsd_1_0");
    assert!(!reference.validator.network_access);
    assert!(!reference.validator.diagnostic_text_retained);
    assert!(!reference.validator.production_dependency);

    assert_eq!(manifest.bounds.maximum_manifest_bytes, 64 * 1024);
    assert_eq!(manifest.bounds.maximum_reference_bytes, 64 * 1024);
    assert_eq!(manifest.bounds.maximum_cases, 64);
    assert_eq!(manifest.bounds.maximum_case_bytes, 1024 * 1024);
    assert_eq!(manifest.bounds.maximum_total_case_bytes, 8 * 1024 * 1024);
    assert_eq!(manifest.bounds.maximum_diagnostics_per_case, 64);
    assert!((manifest_bytes.len() as u64) <= manifest.bounds.maximum_manifest_bytes);
    assert!((reference_bytes.len() as u64) <= manifest.bounds.maximum_reference_bytes);
    assert!(!manifest.network_access);
    assert!(!manifest.provider_data);
    assert!(!manifest.external_schema_bytes_committed);
    assert!(!manifest.warning_capability);
    assert!(!reference.network_access);
    assert!(!reference.provider_data);
    assert!(!reference.schema_bytes_committed);
    assert_eq!(manifest.deterministic_summary_sha256.len(), 64);
    assert_eq!(reference.deterministic_summary_sha256.len(), 64);

    let oracle_by_id: BTreeMap<_, _> = reference
        .cases
        .iter()
        .map(|case| (case.case_id.as_str(), case))
        .collect();
    assert_eq!(oracle_by_id.len(), reference.cases.len());
    assert_eq!(manifest.cases.len(), reference.cases.len());
    assert!(manifest.cases.len() <= manifest.bounds.maximum_cases);

    let mut expected_files =
        BTreeSet::from(["manifest.json".to_owned(), "reference.json".to_owned()]);
    let mut total_case_bytes = 0_u64;
    let mut observed_quadrants = BTreeMap::<String, usize>::new();
    let mut semantic_mismatches = Vec::new();
    for case in &manifest.cases {
        assert!(!case.case_id.is_empty());
        assert!(!case.mutation_class.is_empty());
        assert_eq!(case.relative_path, format!("cases/{}.xml", case.case_id));
        assert!(
            Path::new(&case.relative_path)
                .components()
                .all(|component| matches!(component, Component::Normal(_)))
        );
        expected_files.insert(case.relative_path.clone());

        let document = fs::read(root.join(&case.relative_path))?;
        assert!((document.len() as u64) <= manifest.bounds.maximum_case_bytes);
        assert_eq!(document.len() as u64, case.bytes);
        assert_eq!(sha256(&document), case.sha256);
        total_case_bytes += case.bytes;

        let oracle = oracle_by_id
            .get(case.case_id.as_str())
            .expect("every manifest case must have one XSD oracle result");
        assert_eq!(oracle.fixture_bytes, case.bytes);
        assert_eq!(oracle.fixture_sha256, case.sha256);
        assert_eq!(oracle.xsd_valid, case.registered_xsd_valid);
        assert_eq!(
            oracle.registered_semantic_admitted,
            case.registered_semantic_admitted
        );
        assert_eq!(
            oracle.registered_semantic_category,
            case.registered_semantic_category
        );
        assert_eq!(oracle.stricter_policy_basis, case.stricter_policy_basis);

        let expected_quadrant = format!(
            "xsd_{}_semantic_{}",
            if oracle.xsd_valid { "valid" } else { "invalid" },
            if case.registered_semantic_admitted {
                "admitted"
            } else {
                "rejected"
            }
        );
        assert_eq!(oracle.quadrant, expected_quadrant);
        *observed_quadrants.entry(expected_quadrant).or_default() += 1;

        let semantic_result =
            admit_stationxml(&document, provenance()?, StationXmlLimits::default());
        let actual_admitted = semantic_result.is_ok();
        let actual_category = semantic_result.as_ref().err().map(error_category);
        if actual_admitted != case.registered_semantic_admitted
            || actual_category != case.registered_semantic_category.as_deref()
        {
            semantic_mismatches.push(format!(
                "{}: admitted={actual_admitted}, category={actual_category:?}, \
expected admitted={}, category={:?}, result={semantic_result:?}",
                case.case_id, case.registered_semantic_admitted, case.registered_semantic_category
            ));
        }
        match semantic_result {
            Ok(snapshot) => {
                assert_eq!(snapshot.raw_document(), document);
                assert_eq!(snapshot.raw_sha256().to_string(), case.sha256);
                assert!(matches!(snapshot.schema_version(), "1.1" | "1.2"));
            }
            Err(_error) => {}
        }
        assert!(
            oracle.xsd_valid || !case.registered_semantic_admitted,
            "an XSD-invalid fixture must never be semantically admitted"
        );
        assert_eq!(
            case.stricter_policy_basis.is_some(),
            oracle.xsd_valid && !case.registered_semantic_admitted
        );
    }
    assert!(total_case_bytes <= manifest.bounds.maximum_total_case_bytes);
    assert!(
        semantic_mismatches.is_empty(),
        "production semantic/XSD registrations diverged:\n{}",
        semantic_mismatches.join("\n")
    );

    let mut actual_files = BTreeSet::new();
    collect_files(&root, &root, &mut actual_files)?;
    assert_eq!(actual_files, expected_files);
    assert!(actual_files.iter().all(|path| !path.ends_with(".xsd")));

    assert_eq!(reference.aggregate.case_count, manifest.cases.len());
    assert!(reference.aggregate.all_registered_xsd_verdicts_match);
    assert_eq!(reference.aggregate.xsd_invalid_semantic_admitted_count, 0);
    assert_eq!(reference.aggregate.quadrants.xsd_valid_semantic_admitted, 2);
    assert_eq!(reference.aggregate.quadrants.xsd_valid_semantic_rejected, 2);
    assert_eq!(
        reference.aggregate.quadrants.xsd_invalid_semantic_rejected,
        9
    );
    assert_eq!(
        reference.aggregate.quadrants.xsd_invalid_semantic_admitted,
        0
    );
    assert_eq!(observed_quadrants["xsd_valid_semantic_admitted"], 2);
    assert_eq!(observed_quadrants["xsd_valid_semantic_rejected"], 2);
    assert_eq!(observed_quadrants["xsd_invalid_semantic_rejected"], 9);
    assert!(!observed_quadrants.contains_key("xsd_invalid_semantic_admitted"));

    let claims = &reference.claim_limits;
    assert!(!claims.provider_metadata_correctness);
    assert!(!claims.inventory_completeness);
    assert!(!claims.response_calibration);
    assert!(!claims.live_retrieval);
    assert!(!claims.latency_performance);
    assert!(!claims.scientific_performance);
    assert!(!claims.warning_capability);
    assert!(!claims.operational_qualification);
    Ok(())
}
