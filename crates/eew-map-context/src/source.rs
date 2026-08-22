use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    ContextAdmissionError, ContextRightsManifest,
    manifest::{
        parse_utc, sha256, usize_as_u64, validate_bounded_text_collection, validate_https_url,
        validate_identifier, validate_relative_path_field, validate_rights, validate_sha256,
        validate_text,
    },
};

/// Current source-inventory schema for offline context builds.
pub const CONTEXT_SOURCE_INVENTORY_SCHEMA: &str = "eew.map-context.source-inventory/1";
/// Admission receipt schema for a source inventory.
pub const SOURCE_INVENTORY_RECEIPT_SCHEMA: &str = "eew.map-context.source-inventory-admission/1";
/// Verification receipt schema for exact source bytes.
pub const SOURCE_VERIFICATION_RECEIPT_SCHEMA: &str = "eew.map-context.source-verification/1";
/// Domain separator for the deterministic framed source-snapshot digest.
pub const SOURCE_SNAPSHOT_SCHEMA: &str = "eew.map-context.source-snapshot/1";

/// Hard pre-parse ceiling for one source inventory (128 KiB).
pub const HARD_MAX_SOURCE_INVENTORY_BYTES: usize = 128 * 1024;
/// Hard maximum number of exact source artifacts.
pub const HARD_MAX_SOURCE_ARTIFACTS: usize = 16;
/// Hard ceiling for one source artifact (32 MiB).
pub const HARD_MAX_SOURCE_ARTIFACT_BYTES: u64 = 32 * 1024 * 1024;
/// Hard ceiling for all source artifacts in one snapshot (128 MiB).
pub const HARD_MAX_SOURCE_TOTAL_BYTES: u64 = 128 * 1024 * 1024;

const MAX_IDENTIFIER_BYTES: usize = 128;
const MAX_NAME_BYTES: usize = 256;
const MAX_VERSION_BYTES: usize = 128;
const MAX_ATTRIBUTE_BYTES: usize = 64;
const MAX_GEOMETRY_TYPES: usize = 8;
const MAX_RETAINED_ATTRIBUTES: usize = 32;
const MAX_LIMITATIONS: usize = 32;
const MAX_LIMITATION_BYTES: usize = 1_024;
const MAX_SHA1_BYTES: usize = 40;

const ROLE_DATA: &str = "data";
const ROLE_TERMS: &str = "terms";
const CRS_EPSG_4326: &str = "EPSG:4326";
const AXIS_LONGITUDE_LATITUDE: &str = "longitude_latitude";
const DATUM_WGS84: &str = "WGS84";
const COORDINATE_ENCODING: &str = "signed_microdegrees";
const COORDINATE_SCALE_PER_DEGREE: u32 = 1_000_000;
const FEATURE_ORDER: &str = "source_file_then_feature_index";

const ALLOWED_GEOMETRY_TYPES: [&str; 5] = [
    "Point",
    "LineString",
    "MultiLineString",
    "Polygon",
    "MultiPolygon",
];

/// Caller-selected source-verification ceilings bounded by hard maxima.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ContextSourceLimits {
    max_inventory_bytes: usize,
    max_artifacts: usize,
    max_artifact_bytes: u64,
    max_total_artifact_bytes: u64,
}

impl ContextSourceLimits {
    /// Constructs explicit offline source-verification ceilings.
    pub fn new(
        max_inventory_bytes: usize,
        max_artifacts: usize,
        max_artifact_bytes: u64,
        max_total_artifact_bytes: u64,
    ) -> Result<Self, ContextAdmissionError> {
        if max_inventory_bytes == 0 || max_inventory_bytes > HARD_MAX_SOURCE_INVENTORY_BYTES {
            return Err(ContextAdmissionError::ResourceLimit {
                resource: "source_policy.max_inventory_bytes",
                declared: usize_as_u64(max_inventory_bytes)?,
                maximum: usize_as_u64(HARD_MAX_SOURCE_INVENTORY_BYTES)?,
            });
        }
        if max_artifacts == 0 || max_artifacts > HARD_MAX_SOURCE_ARTIFACTS {
            return Err(ContextAdmissionError::ResourceLimit {
                resource: "source_policy.max_artifacts",
                declared: usize_as_u64(max_artifacts)?,
                maximum: usize_as_u64(HARD_MAX_SOURCE_ARTIFACTS)?,
            });
        }
        if max_artifact_bytes == 0 || max_artifact_bytes > HARD_MAX_SOURCE_ARTIFACT_BYTES {
            return Err(ContextAdmissionError::ResourceLimit {
                resource: "source_policy.max_artifact_bytes",
                declared: max_artifact_bytes,
                maximum: HARD_MAX_SOURCE_ARTIFACT_BYTES,
            });
        }
        if max_total_artifact_bytes < max_artifact_bytes
            || max_total_artifact_bytes > HARD_MAX_SOURCE_TOTAL_BYTES
        {
            return Err(ContextAdmissionError::ResourceLimit {
                resource: "source_policy.max_total_artifact_bytes",
                declared: max_total_artifact_bytes,
                maximum: HARD_MAX_SOURCE_TOTAL_BYTES,
            });
        }
        Ok(Self {
            max_inventory_bytes,
            max_artifacts,
            max_artifact_bytes,
            max_total_artifact_bytes,
        })
    }

    /// Pre-parse source-inventory byte ceiling.
    #[must_use]
    pub const fn max_inventory_bytes(self) -> usize {
        self.max_inventory_bytes
    }

    /// Exact artifact-count ceiling.
    #[must_use]
    pub const fn max_artifacts(self) -> usize {
        self.max_artifacts
    }

    /// Per-artifact byte ceiling.
    #[must_use]
    pub const fn max_artifact_bytes(self) -> u64 {
        self.max_artifact_bytes
    }

    /// Complete source-snapshot byte ceiling.
    #[must_use]
    pub const fn max_total_artifact_bytes(self) -> u64 {
        self.max_total_artifact_bytes
    }
}

/// Exact source-release identity a caller is willing to admit.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContextSourceIdentity {
    inventory_id: String,
    inventory_sha256: String,
    source_id: String,
    release_tag: String,
    release_commit_sha1: String,
    license_expression: String,
    source_snapshot_sha256: String,
}

impl ContextSourceIdentity {
    /// Constructs one fully pinned source identity.
    pub fn new(
        inventory_id: impl Into<String>,
        inventory_sha256: impl Into<String>,
        source_id: impl Into<String>,
        release_tag: impl Into<String>,
        release_commit_sha1: impl Into<String>,
        license_expression: impl Into<String>,
        source_snapshot_sha256: impl Into<String>,
    ) -> Result<Self, ContextAdmissionError> {
        let identity = Self {
            inventory_id: inventory_id.into(),
            inventory_sha256: inventory_sha256.into(),
            source_id: source_id.into(),
            release_tag: release_tag.into(),
            release_commit_sha1: release_commit_sha1.into(),
            license_expression: license_expression.into(),
            source_snapshot_sha256: source_snapshot_sha256.into(),
        };
        validate_identifier(
            "source_policy.inventory_id",
            &identity.inventory_id,
            MAX_IDENTIFIER_BYTES,
        )?;
        validate_sha256("source_policy.inventory_sha256", &identity.inventory_sha256)?;
        validate_identifier(
            "source_policy.source_id",
            &identity.source_id,
            MAX_IDENTIFIER_BYTES,
        )?;
        validate_text(
            "source_policy.release_tag",
            &identity.release_tag,
            MAX_VERSION_BYTES,
            false,
        )?;
        validate_sha1(
            "source_policy.release_commit_sha1",
            &identity.release_commit_sha1,
        )?;
        validate_text(
            "source_policy.license_expression",
            &identity.license_expression,
            MAX_NAME_BYTES,
            false,
        )?;
        if identity.license_expression.eq_ignore_ascii_case("unknown") {
            return Err(ContextAdmissionError::RightsNotAllowed {
                field: "source_policy.license_expression",
                observed: identity.license_expression,
            });
        }
        validate_sha256(
            "source_policy.source_snapshot_sha256",
            &identity.source_snapshot_sha256,
        )?;
        Ok(identity)
    }
}

/// Exact package/style identity authorized for the source build.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContextSourceBuildIdentity {
    format_id: String,
    format_version: u16,
    style_id: String,
    style_version: u16,
}

impl ContextSourceBuildIdentity {
    /// Constructs one explicit format/style pair.
    pub fn new(
        format_id: impl Into<String>,
        format_version: u16,
        style_id: impl Into<String>,
        style_version: u16,
    ) -> Result<Self, ContextAdmissionError> {
        let identity = Self {
            format_id: format_id.into(),
            format_version,
            style_id: style_id.into(),
            style_version,
        };
        validate_identifier(
            "source_policy.format_id",
            &identity.format_id,
            MAX_IDENTIFIER_BYTES,
        )?;
        validate_identifier(
            "source_policy.style_id",
            &identity.style_id,
            MAX_IDENTIFIER_BYTES,
        )?;
        if format_version == 0 || style_version == 0 {
            return Err(ContextAdmissionError::InvalidField {
                field: "source_policy.build_version",
                requirement: "format and style versions must be at least 1",
            });
        }
        Ok(identity)
    }
}

/// Complete fail-closed policy for one offline source inventory.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContextSourceAdmissionPolicy {
    source: ContextSourceIdentity,
    build: ContextSourceBuildIdentity,
    limits: ContextSourceLimits,
}

impl ContextSourceAdmissionPolicy {
    /// Combines exact source/build identity with bounded resource ceilings.
    #[must_use]
    pub const fn new(
        source: ContextSourceIdentity,
        build: ContextSourceBuildIdentity,
        limits: ContextSourceLimits,
    ) -> Self {
        Self {
            source,
            build,
            limits,
        }
    }

    /// Caller-selected source-verification ceilings.
    #[must_use]
    pub const fn limits(&self) -> ContextSourceLimits {
        self.limits
    }
}

/// Strict version-1 inventory for exact upstream context inputs.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextSourceInventoryV1 {
    /// Exact inventory schema.
    pub schema_version: String,
    /// Stable identity of this input/build declaration.
    pub inventory_id: String,
    /// Upstream release and rights declaration.
    pub source: ContextSourceRelease,
    /// Every exact data or terms artifact in the source snapshot.
    pub artifacts: Vec<ContextSourceArtifact>,
    /// Framed SHA-256 over every exact artifact byte sequence.
    pub source_snapshot_sha256: String,
    /// Deterministic build contract.
    pub build: ContextSourceBuildPlan,
    /// Explicit source and use limitations.
    pub known_limitations: Vec<String>,
}

/// Upstream release identity and legally relevant terms.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextSourceRelease {
    /// Stable source identity.
    pub id: String,
    /// Human-readable source name.
    pub name: String,
    /// Exact upstream release tag.
    pub release_tag: String,
    /// Exact immutable upstream commit SHA-1.
    pub release_commit_sha1: String,
    /// Human-readable release page.
    pub release_url: String,
    /// Canonical upstream repository or dataset page.
    pub canonical_url: String,
    /// UTC release-publication timestamp.
    pub published_at_utc: String,
    /// UTC source-observation timestamp.
    pub retrieved_at_utc: String,
    /// Whether the terms require attribution.
    pub attribution_required: bool,
    /// Retained citation even when attribution is optional.
    pub citation: String,
    /// Exact legal disposition used by the build.
    pub rights: ContextRightsManifest,
}

/// One immutable upstream file admitted to the source snapshot.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextSourceArtifact {
    /// Stable artifact identity used by the snapshot framing.
    pub id: String,
    /// `data` or `terms`.
    pub role: String,
    /// Output layer identity for data; absent for terms.
    pub layer_id: Option<String>,
    /// Theme-level version for data; absent for terms.
    pub theme_version: Option<String>,
    /// Portable caller-supplied local path.
    pub relative_path: String,
    /// Exact path inside the pinned upstream commit.
    pub upstream_path: String,
    /// Immutable raw URL containing the exact commit identity.
    pub canonical_url: String,
    /// Exact byte count.
    pub bytes: u64,
    /// Exact raw-byte SHA-256.
    pub sha256: String,
    /// Upstream Git blob SHA-1, retained as a second identity only.
    pub git_blob_sha1: String,
    /// Geometry types permitted for a data input.
    pub geometry_types: Vec<String>,
    /// Exact attributes the generator may retain.
    pub retained_attributes: Vec<String>,
}

/// Deterministic transformation contract, not a runtime renderer style.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextSourceBuildPlan {
    /// Stable project generator identity.
    pub generator_id: String,
    /// Generator contract version.
    pub generator_version: u16,
    /// Output package format identity.
    pub format_id: String,
    /// Output package format version.
    pub format_version: u16,
    /// Future renderer style identity.
    pub style_id: String,
    /// Future renderer style version.
    pub style_version: u16,
    /// Source/output coordinate reference system.
    pub crs: String,
    /// Tuple axis order.
    pub axis_order: String,
    /// Datum/reference frame.
    pub datum: String,
    /// Integer coordinate encoding.
    pub coordinate_encoding: String,
    /// Integer units per degree.
    pub coordinate_scale_per_degree: u32,
    /// Deterministic feature ordering rule.
    pub feature_order: String,
    /// Complete output layer order.
    pub layer_order: Vec<String>,
}

#[derive(Deserialize)]
struct SourceInventoryVersionProbe {
    schema_version: String,
}

/// Stable summary of successful source-inventory admission.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ContextSourceInventoryReceipt {
    /// Receipt schema.
    pub schema_version: &'static str,
    /// Stable inventory identity.
    pub inventory_id: String,
    /// SHA-256 of exact inventory JSON bytes.
    pub inventory_sha256: String,
    /// Stable upstream source identity.
    pub source_id: String,
    /// Exact upstream release tag.
    pub release_tag: String,
    /// Exact upstream commit SHA-1.
    pub release_commit_sha1: String,
    /// Explicit license/public-domain expression.
    pub license_expression: String,
    /// Expected complete source snapshot SHA-256.
    pub source_snapshot_sha256: String,
    /// Total admitted artifacts, including terms.
    pub artifact_count: u32,
    /// Number of data artifacts.
    pub data_artifact_count: u32,
    /// Exact sum of all artifact byte counts.
    pub total_artifact_bytes: u64,
    /// Output package format identity.
    pub format_id: String,
    /// Future renderer style identity.
    pub style_id: String,
    /// Source verification performs no network access.
    pub network_access: bool,
}

/// A source inventory that passed schema, identity, rights, and bounds checks.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AdmittedContextSourceInventory {
    inventory: ContextSourceInventoryV1,
    receipt: ContextSourceInventoryReceipt,
}

impl AdmittedContextSourceInventory {
    /// Validated source and build declaration.
    #[must_use]
    pub const fn inventory(&self) -> &ContextSourceInventoryV1 {
        &self.inventory
    }

    /// Stable admission receipt.
    #[must_use]
    pub const fn receipt(&self) -> &ContextSourceInventoryReceipt {
        &self.receipt
    }
}

/// Caller-supplied bytes for one source artifact.
#[derive(Clone, Copy, Debug)]
pub struct ContextSourceArtifactInput<'a> {
    id: &'a str,
    relative_path: &'a str,
    bytes: &'a [u8],
}

impl<'a> ContextSourceArtifactInput<'a> {
    /// Pairs exact caller bytes with their declared identity and portable path.
    #[must_use]
    pub const fn new(id: &'a str, relative_path: &'a str, bytes: &'a [u8]) -> Self {
        Self {
            id,
            relative_path,
            bytes,
        }
    }
}

/// One exact source artifact after size and hash verification.
#[derive(Debug)]
pub struct VerifiedContextSourceArtifact<'a> {
    manifest: &'a ContextSourceArtifact,
    bytes: &'a [u8],
}

impl VerifiedContextSourceArtifact<'_> {
    /// Admitted artifact declaration.
    #[must_use]
    pub const fn manifest(&self) -> &ContextSourceArtifact {
        self.manifest
    }

    /// Exact verified bytes.
    #[must_use]
    pub const fn bytes(&self) -> &[u8] {
        self.bytes
    }
}

/// Stable proof that all exact source files matched the admitted snapshot.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ContextSourceVerificationReceipt {
    /// Verification receipt schema.
    pub schema_version: &'static str,
    /// Stable inventory identity.
    pub inventory_id: String,
    /// Exact inventory JSON hash.
    pub inventory_sha256: String,
    /// Recomputed framed snapshot hash.
    pub source_snapshot_sha256: String,
    /// Number of exact artifacts verified.
    pub verified_artifact_count: u32,
    /// Number of exact bytes verified.
    pub verified_artifact_bytes: u64,
    /// Verification performs no network access.
    pub network_access: bool,
}

/// Exact source bytes paired with the inventory that admitted them.
#[derive(Debug)]
pub struct VerifiedContextSourceSnapshot<'a> {
    admitted: &'a AdmittedContextSourceInventory,
    artifacts: Vec<VerifiedContextSourceArtifact<'a>>,
    receipt: ContextSourceVerificationReceipt,
}

impl VerifiedContextSourceSnapshot<'_> {
    /// Admitted source/build contract.
    #[must_use]
    pub const fn admitted_inventory(&self) -> &AdmittedContextSourceInventory {
        self.admitted
    }

    /// Exact artifacts in inventory order.
    #[must_use]
    pub fn artifacts(&self) -> &[VerifiedContextSourceArtifact<'_>] {
        &self.artifacts
    }

    /// Stable exact-byte verification receipt.
    #[must_use]
    pub const fn receipt(&self) -> &ContextSourceVerificationReceipt {
        &self.receipt
    }
}

/// Parses and admits one exact offline source/build inventory.
pub fn admit_context_source_inventory(
    bytes: &[u8],
    policy: &ContextSourceAdmissionPolicy,
) -> Result<AdmittedContextSourceInventory, ContextAdmissionError> {
    if bytes.len() > policy.limits.max_inventory_bytes {
        return Err(ContextAdmissionError::SourceInventoryTooLarge {
            actual: bytes.len(),
            maximum: policy.limits.max_inventory_bytes,
        });
    }
    let probe: SourceInventoryVersionProbe =
        serde_json::from_slice(bytes).map_err(|source| ContextAdmissionError::Json {
            stage: "context source inventory version",
            source,
        })?;
    if probe.schema_version != CONTEXT_SOURCE_INVENTORY_SCHEMA {
        return Err(ContextAdmissionError::UnsupportedSchema {
            found: probe.schema_version,
            supported: CONTEXT_SOURCE_INVENTORY_SCHEMA,
        });
    }
    let inventory: ContextSourceInventoryV1 =
        serde_json::from_slice(bytes).map_err(|source| ContextAdmissionError::Json {
            stage: "context source inventory",
            source,
        })?;
    let (data_artifact_count, total_artifact_bytes) = validate_inventory(&inventory, policy)?;
    let inventory_sha256 = sha256(bytes);
    if inventory_sha256 != policy.source.inventory_sha256 {
        return Err(ContextAdmissionError::SourceInventoryHashMismatch {
            expected: policy.source.inventory_sha256.clone(),
            observed: inventory_sha256,
        });
    }
    let artifact_count = u32::try_from(inventory.artifacts.len()).map_err(|_| {
        ContextAdmissionError::InvalidField {
            field: "source.artifacts",
            requirement: "count must fit an unsigned 32-bit receipt field",
        }
    })?;
    let receipt = ContextSourceInventoryReceipt {
        schema_version: SOURCE_INVENTORY_RECEIPT_SCHEMA,
        inventory_id: inventory.inventory_id.clone(),
        inventory_sha256,
        source_id: inventory.source.id.clone(),
        release_tag: inventory.source.release_tag.clone(),
        release_commit_sha1: inventory.source.release_commit_sha1.clone(),
        license_expression: inventory.source.rights.license_expression.clone(),
        source_snapshot_sha256: inventory.source_snapshot_sha256.clone(),
        artifact_count,
        data_artifact_count,
        total_artifact_bytes,
        format_id: inventory.build.format_id.clone(),
        style_id: inventory.build.style_id.clone(),
        network_access: false,
    };
    Ok(AdmittedContextSourceInventory { inventory, receipt })
}

/// Verifies every and only the admitted source artifact without file/network I/O.
///
/// The digest is SHA-256 over the ASCII domain separator
/// `eew.map-context.source-snapshot/1\0`, followed by artifacts sorted by ID.
/// Each artifact contributes big-endian `u32` ID length, ID bytes, big-endian
/// `u32` relative-path length, path bytes, big-endian `u64` content length, and
/// exact content bytes.
pub fn verify_context_source_artifacts<'a>(
    admitted: &'a AdmittedContextSourceInventory,
    inputs: &'a [ContextSourceArtifactInput<'a>],
) -> Result<VerifiedContextSourceSnapshot<'a>, ContextAdmissionError> {
    let expected_count = admitted.inventory.artifacts.len();
    if inputs.len() != expected_count {
        return Err(ContextAdmissionError::SourceArtifactCountMismatch {
            expected: expected_count,
            observed: inputs.len(),
        });
    }

    let expected_ids = admitted
        .inventory
        .artifacts
        .iter()
        .map(|artifact| artifact.id.as_str())
        .collect::<BTreeSet<_>>();
    let mut supplied = BTreeMap::new();
    for input in inputs {
        if !expected_ids.contains(input.id) || supplied.insert(input.id, input).is_some() {
            return Err(ContextAdmissionError::UnexpectedSourceArtifact {
                id: input.id.to_owned(),
            });
        }
    }

    let mut sorted = admitted.inventory.artifacts.iter().collect::<Vec<_>>();
    sorted.sort_by(|left, right| left.id.cmp(&right.id));
    let mut hasher = Sha256::new();
    hasher.update(SOURCE_SNAPSHOT_SCHEMA.as_bytes());
    hasher.update([0]);
    let mut verified_by_id = BTreeMap::new();
    let mut verified_bytes = 0_u64;
    for artifact in sorted {
        let input = supplied.get(artifact.id.as_str()).copied().ok_or_else(|| {
            ContextAdmissionError::MissingSourceArtifact {
                id: artifact.id.clone(),
            }
        })?;
        if input.relative_path != artifact.relative_path {
            return Err(ContextAdmissionError::SourceArtifactPathMismatch {
                id: artifact.id.clone(),
                expected: artifact.relative_path.clone(),
                observed: input.relative_path.to_owned(),
            });
        }
        let observed =
            u64::try_from(input.bytes.len()).map_err(|_| ContextAdmissionError::InvalidField {
                field: "source.artifacts[].actual_bytes",
                requirement: "count must fit an unsigned 64-bit field",
            })?;
        if observed != artifact.bytes {
            return Err(ContextAdmissionError::SourceArtifactSizeMismatch {
                id: artifact.id.clone(),
                expected: artifact.bytes,
                observed,
            });
        }
        let observed_hash = sha256(input.bytes);
        if observed_hash != artifact.sha256 {
            return Err(ContextAdmissionError::SourceArtifactHashMismatch {
                id: artifact.id.clone(),
                expected: artifact.sha256.clone(),
                observed: observed_hash,
            });
        }
        update_snapshot_digest(
            &mut hasher,
            artifact.id.as_bytes(),
            artifact.relative_path.as_bytes(),
            input.bytes,
        )?;
        verified_bytes =
            verified_bytes
                .checked_add(observed)
                .ok_or(ContextAdmissionError::ResourceLimit {
                    resource: "source.verified_artifact_bytes",
                    declared: u64::MAX,
                    maximum: admitted.receipt.total_artifact_bytes,
                })?;
        verified_by_id.insert(artifact.id.as_str(), input.bytes);
    }

    let observed_snapshot = hex::encode(hasher.finalize());
    if observed_snapshot != admitted.inventory.source_snapshot_sha256 {
        return Err(ContextAdmissionError::SourceSnapshotHashMismatch {
            expected: admitted.inventory.source_snapshot_sha256.clone(),
            observed: observed_snapshot,
        });
    }
    let artifacts = admitted
        .inventory
        .artifacts
        .iter()
        .map(|artifact| {
            let bytes = verified_by_id
                .get(artifact.id.as_str())
                .copied()
                .ok_or_else(|| ContextAdmissionError::MissingSourceArtifact {
                    id: artifact.id.clone(),
                })?;
            Ok(VerifiedContextSourceArtifact {
                manifest: artifact,
                bytes,
            })
        })
        .collect::<Result<Vec<_>, ContextAdmissionError>>()?;
    let receipt = ContextSourceVerificationReceipt {
        schema_version: SOURCE_VERIFICATION_RECEIPT_SCHEMA,
        inventory_id: admitted.inventory.inventory_id.clone(),
        inventory_sha256: admitted.receipt.inventory_sha256.clone(),
        source_snapshot_sha256: observed_snapshot,
        verified_artifact_count: admitted.receipt.artifact_count,
        verified_artifact_bytes: verified_bytes,
        network_access: false,
    };
    Ok(VerifiedContextSourceSnapshot {
        admitted,
        artifacts,
        receipt,
    })
}

fn validate_inventory(
    inventory: &ContextSourceInventoryV1,
    policy: &ContextSourceAdmissionPolicy,
) -> Result<(u32, u64), ContextAdmissionError> {
    validate_identifier(
        "source.inventory_id",
        &inventory.inventory_id,
        MAX_IDENTIFIER_BYTES,
    )?;
    require_expected(
        "source.inventory_id",
        &inventory.inventory_id,
        &policy.source.inventory_id,
    )?;
    validate_release(&inventory.source, policy)?;
    validate_sha256(
        "source.source_snapshot_sha256",
        &inventory.source_snapshot_sha256,
    )?;
    require_expected(
        "source.source_snapshot_sha256",
        &inventory.source_snapshot_sha256,
        &policy.source.source_snapshot_sha256,
    )?;
    let (data_artifact_count, total_artifact_bytes, layer_ids) =
        validate_artifacts(&inventory.artifacts, &inventory.source, policy.limits)?;
    validate_build(&inventory.build, &policy.build, &layer_ids)?;
    validate_bounded_text_collection(
        "source.known_limitations",
        &inventory.known_limitations,
        MAX_LIMITATIONS,
        MAX_LIMITATION_BYTES,
        true,
    )?;
    Ok((data_artifact_count, total_artifact_bytes))
}

fn validate_release(
    source: &ContextSourceRelease,
    policy: &ContextSourceAdmissionPolicy,
) -> Result<(), ContextAdmissionError> {
    validate_identifier("source.id", &source.id, MAX_IDENTIFIER_BYTES)?;
    require_expected("source.id", &source.id, &policy.source.source_id)?;
    validate_text("source.name", &source.name, MAX_NAME_BYTES, false)?;
    validate_text(
        "source.release_tag",
        &source.release_tag,
        MAX_VERSION_BYTES,
        false,
    )?;
    require_expected(
        "source.release_tag",
        &source.release_tag,
        &policy.source.release_tag,
    )?;
    validate_sha1("source.release_commit_sha1", &source.release_commit_sha1)?;
    require_expected(
        "source.release_commit_sha1",
        &source.release_commit_sha1,
        &policy.source.release_commit_sha1,
    )?;
    validate_https_url("source.release_url", &source.release_url)?;
    validate_https_url("source.canonical_url", &source.canonical_url)?;
    let published = parse_utc("source.published_at_utc", &source.published_at_utc)?;
    let retrieved = parse_utc("source.retrieved_at_utc", &source.retrieved_at_utc)?;
    if retrieved < published {
        return Err(ContextAdmissionError::InvalidField {
            field: "source.retrieved_at_utc",
            requirement: "must not precede source.published_at_utc",
        });
    }
    validate_text("source.citation", &source.citation, MAX_NAME_BYTES, false)?;
    validate_rights(&source.rights)?;
    require_expected(
        "source.rights.license_expression",
        &source.rights.license_expression,
        &policy.source.license_expression,
    )?;
    if source.attribution_required && source.rights.attribution.trim().is_empty() {
        return Err(ContextAdmissionError::InvalidField {
            field: "source.rights.attribution",
            requirement: "must be present when attribution_required is true",
        });
    }
    Ok(())
}

fn validate_artifacts<'a>(
    artifacts: &'a [ContextSourceArtifact],
    source: &ContextSourceRelease,
    limits: ContextSourceLimits,
) -> Result<(u32, u64, BTreeSet<&'a str>), ContextAdmissionError> {
    if artifacts.is_empty() || artifacts.len() > limits.max_artifacts {
        return Err(ContextAdmissionError::ResourceLimit {
            resource: "source.artifacts",
            declared: usize_as_u64(artifacts.len())?,
            maximum: usize_as_u64(limits.max_artifacts)?,
        });
    }
    let mut ids = BTreeSet::new();
    let mut paths = BTreeSet::new();
    let mut layers = BTreeSet::new();
    let mut terms_count = 0_u32;
    let mut data_count = 0_u32;
    let mut total_bytes = 0_u64;
    for artifact in artifacts {
        validate_identifier("source.artifacts[].id", &artifact.id, MAX_IDENTIFIER_BYTES)?;
        if !ids.insert(artifact.id.as_str()) {
            return Err(ContextAdmissionError::DuplicateValue {
                field: "source.artifacts[].id",
                value: artifact.id.clone(),
            });
        }
        validate_relative_path_field("source.artifacts[].relative_path", &artifact.relative_path)?;
        validate_relative_path_field("source.artifacts[].upstream_path", &artifact.upstream_path)?;
        if !paths.insert(artifact.relative_path.as_str()) {
            return Err(ContextAdmissionError::DuplicateValue {
                field: "source.artifacts[].relative_path",
                value: artifact.relative_path.clone(),
            });
        }
        validate_https_url("source.artifacts[].canonical_url", &artifact.canonical_url)?;
        let commit_component = format!("/{}/", source.release_commit_sha1);
        if !artifact.canonical_url.contains(&commit_component)
            || !artifact.canonical_url.ends_with(&artifact.upstream_path)
        {
            return Err(ContextAdmissionError::InvalidField {
                field: "source.artifacts[].canonical_url",
                requirement: "must contain the exact release commit and end with upstream_path",
            });
        }
        if artifact.bytes == 0 || artifact.bytes > limits.max_artifact_bytes {
            return Err(ContextAdmissionError::ResourceLimit {
                resource: "source.artifacts[].bytes",
                declared: artifact.bytes,
                maximum: limits.max_artifact_bytes,
            });
        }
        total_bytes = total_bytes.checked_add(artifact.bytes).ok_or(
            ContextAdmissionError::ResourceLimit {
                resource: "source.total_artifact_bytes",
                declared: u64::MAX,
                maximum: limits.max_total_artifact_bytes,
            },
        )?;
        if total_bytes > limits.max_total_artifact_bytes {
            return Err(ContextAdmissionError::ResourceLimit {
                resource: "source.total_artifact_bytes",
                declared: total_bytes,
                maximum: limits.max_total_artifact_bytes,
            });
        }
        validate_sha256("source.artifacts[].sha256", &artifact.sha256)?;
        validate_sha1("source.artifacts[].git_blob_sha1", &artifact.git_blob_sha1)?;

        match artifact.role.as_str() {
            ROLE_DATA => {
                data_count =
                    data_count
                        .checked_add(1)
                        .ok_or(ContextAdmissionError::InvalidField {
                            field: "source.artifacts",
                            requirement: "data count must fit an unsigned 32-bit field",
                        })?;
                validate_data_artifact(artifact, &mut layers)?;
            }
            ROLE_TERMS => {
                terms_count =
                    terms_count
                        .checked_add(1)
                        .ok_or(ContextAdmissionError::InvalidField {
                            field: "source.artifacts",
                            requirement: "terms count must fit an unsigned 32-bit field",
                        })?;
                validate_terms_artifact(artifact)?;
            }
            _ => {
                return Err(ContextAdmissionError::UnsupportedValue {
                    field: "source.artifacts[].role",
                    observed: artifact.role.clone(),
                    supported: "data|terms".to_owned(),
                });
            }
        }
    }
    if terms_count != 1 || data_count == 0 {
        return Err(ContextAdmissionError::InvalidField {
            field: "source.artifacts",
            requirement: "must contain exactly one terms artifact and at least one data artifact",
        });
    }
    Ok((data_count, total_bytes, layers))
}

fn validate_data_artifact<'a>(
    artifact: &'a ContextSourceArtifact,
    layers: &mut BTreeSet<&'a str>,
) -> Result<(), ContextAdmissionError> {
    let layer_id = artifact
        .layer_id
        .as_deref()
        .ok_or(ContextAdmissionError::InvalidField {
            field: "source.artifacts[].layer_id",
            requirement: "must be present for a data artifact",
        })?;
    validate_identifier(
        "source.artifacts[].layer_id",
        layer_id,
        MAX_IDENTIFIER_BYTES,
    )?;
    if !layers.insert(layer_id) {
        return Err(ContextAdmissionError::DuplicateValue {
            field: "source.artifacts[].layer_id",
            value: layer_id.to_owned(),
        });
    }
    let theme_version =
        artifact
            .theme_version
            .as_deref()
            .ok_or(ContextAdmissionError::InvalidField {
                field: "source.artifacts[].theme_version",
                requirement: "must be present for a data artifact",
            })?;
    validate_text(
        "source.artifacts[].theme_version",
        theme_version,
        MAX_VERSION_BYTES,
        false,
    )?;
    if artifact.geometry_types.is_empty() || artifact.geometry_types.len() > MAX_GEOMETRY_TYPES {
        return Err(ContextAdmissionError::InvalidField {
            field: "source.artifacts[].geometry_types",
            requirement: "must contain between 1 and 8 supported geometry types",
        });
    }
    let mut geometry_types = BTreeSet::new();
    for geometry_type in &artifact.geometry_types {
        if !ALLOWED_GEOMETRY_TYPES.contains(&geometry_type.as_str()) {
            return Err(ContextAdmissionError::UnsupportedValue {
                field: "source.artifacts[].geometry_types[]",
                observed: geometry_type.clone(),
                supported: ALLOWED_GEOMETRY_TYPES.join("|"),
            });
        }
        if !geometry_types.insert(geometry_type.as_str()) {
            return Err(ContextAdmissionError::DuplicateValue {
                field: "source.artifacts[].geometry_types",
                value: geometry_type.clone(),
            });
        }
    }
    if artifact.retained_attributes.len() > MAX_RETAINED_ATTRIBUTES {
        return Err(ContextAdmissionError::ResourceLimit {
            resource: "source.artifacts[].retained_attributes",
            declared: usize_as_u64(artifact.retained_attributes.len())?,
            maximum: usize_as_u64(MAX_RETAINED_ATTRIBUTES)?,
        });
    }
    let mut attributes = BTreeSet::new();
    for attribute in &artifact.retained_attributes {
        validate_attribute(attribute)?;
        if !attributes.insert(attribute.as_str()) {
            return Err(ContextAdmissionError::DuplicateValue {
                field: "source.artifacts[].retained_attributes",
                value: attribute.clone(),
            });
        }
    }
    Ok(())
}

fn validate_terms_artifact(artifact: &ContextSourceArtifact) -> Result<(), ContextAdmissionError> {
    if artifact.layer_id.is_some()
        || artifact.theme_version.is_some()
        || !artifact.geometry_types.is_empty()
        || !artifact.retained_attributes.is_empty()
    {
        return Err(ContextAdmissionError::InvalidField {
            field: "source.artifacts[].terms",
            requirement: "terms artifacts cannot declare layer, theme, geometry, or attributes",
        });
    }
    Ok(())
}

fn validate_build(
    build: &ContextSourceBuildPlan,
    policy: &ContextSourceBuildIdentity,
    layers: &BTreeSet<&str>,
) -> Result<(), ContextAdmissionError> {
    validate_identifier(
        "source.build.generator_id",
        &build.generator_id,
        MAX_IDENTIFIER_BYTES,
    )?;
    if build.generator_version == 0 {
        return Err(ContextAdmissionError::InvalidField {
            field: "source.build.generator_version",
            requirement: "must be at least 1",
        });
    }
    validate_identifier(
        "source.build.format_id",
        &build.format_id,
        MAX_IDENTIFIER_BYTES,
    )?;
    validate_identifier(
        "source.build.style_id",
        &build.style_id,
        MAX_IDENTIFIER_BYTES,
    )?;
    if build.format_id != policy.format_id || build.format_version != policy.format_version {
        return Err(ContextAdmissionError::UnsupportedValue {
            field: "source.build.format",
            observed: format!("{}@{}", build.format_id, build.format_version),
            supported: format!("{}@{}", policy.format_id, policy.format_version),
        });
    }
    if build.style_id != policy.style_id || build.style_version != policy.style_version {
        return Err(ContextAdmissionError::UnsupportedValue {
            field: "source.build.style",
            observed: format!("{}@{}", build.style_id, build.style_version),
            supported: format!("{}@{}", policy.style_id, policy.style_version),
        });
    }
    require_static("source.build.crs", &build.crs, CRS_EPSG_4326)?;
    require_static(
        "source.build.axis_order",
        &build.axis_order,
        AXIS_LONGITUDE_LATITUDE,
    )?;
    require_static("source.build.datum", &build.datum, DATUM_WGS84)?;
    require_static(
        "source.build.coordinate_encoding",
        &build.coordinate_encoding,
        COORDINATE_ENCODING,
    )?;
    if build.coordinate_scale_per_degree != COORDINATE_SCALE_PER_DEGREE {
        return Err(ContextAdmissionError::UnsupportedValue {
            field: "source.build.coordinate_scale_per_degree",
            observed: build.coordinate_scale_per_degree.to_string(),
            supported: COORDINATE_SCALE_PER_DEGREE.to_string(),
        });
    }
    require_static(
        "source.build.feature_order",
        &build.feature_order,
        FEATURE_ORDER,
    )?;
    if build.layer_order.len() != layers.len() {
        return Err(ContextAdmissionError::InvalidField {
            field: "source.build.layer_order",
            requirement: "must contain every data layer exactly once",
        });
    }
    let mut ordered = BTreeSet::new();
    for layer in &build.layer_order {
        validate_identifier("source.build.layer_order[]", layer, MAX_IDENTIFIER_BYTES)?;
        if !ordered.insert(layer.as_str()) {
            return Err(ContextAdmissionError::DuplicateValue {
                field: "source.build.layer_order",
                value: layer.clone(),
            });
        }
        if !layers.contains(layer.as_str()) {
            return Err(ContextAdmissionError::MissingReference {
                field: "source.build.layer_order",
                value: layer.clone(),
            });
        }
    }
    Ok(())
}

fn validate_attribute(value: &str) -> Result<(), ContextAdmissionError> {
    if value.is_empty()
        || value.len() > MAX_ATTRIBUTE_BYTES
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return Err(ContextAdmissionError::InvalidField {
            field: "source.artifacts[].retained_attributes[]",
            requirement: "must be a bounded ASCII attribute token",
        });
    }
    Ok(())
}

fn validate_sha1(field: &'static str, value: &str) -> Result<(), ContextAdmissionError> {
    if value.len() != MAX_SHA1_BYTES
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(ContextAdmissionError::InvalidField {
            field,
            requirement: "must be exactly 40 lower-case hexadecimal Git SHA-1 characters",
        });
    }
    Ok(())
}

fn require_expected(
    field: &'static str,
    observed: &str,
    expected: &str,
) -> Result<(), ContextAdmissionError> {
    if observed == expected {
        Ok(())
    } else {
        Err(ContextAdmissionError::UnsupportedValue {
            field,
            observed: observed.to_owned(),
            supported: expected.to_owned(),
        })
    }
}

fn require_static(
    field: &'static str,
    observed: &str,
    expected: &'static str,
) -> Result<(), ContextAdmissionError> {
    require_expected(field, observed, expected)
}

fn update_snapshot_digest(
    hasher: &mut Sha256,
    id: &[u8],
    relative_path: &[u8],
    bytes: &[u8],
) -> Result<(), ContextAdmissionError> {
    let id_length = u32::try_from(id.len()).map_err(|_| ContextAdmissionError::InvalidField {
        field: "source.artifacts[].id",
        requirement: "byte length must fit an unsigned 32-bit frame",
    })?;
    let path_length =
        u32::try_from(relative_path.len()).map_err(|_| ContextAdmissionError::InvalidField {
            field: "source.artifacts[].relative_path",
            requirement: "byte length must fit an unsigned 32-bit frame",
        })?;
    let content_length =
        u64::try_from(bytes.len()).map_err(|_| ContextAdmissionError::InvalidField {
            field: "source.artifacts[].actual_bytes",
            requirement: "byte length must fit an unsigned 64-bit frame",
        })?;
    hasher.update(id_length.to_be_bytes());
    hasher.update(id);
    hasher.update(path_length.to_be_bytes());
    hasher.update(relative_path);
    hasher.update(content_length.to_be_bytes());
    hasher.update(bytes);
    Ok(())
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use serde_json::{Value, json};

    use super::*;
    use crate::ContextAdmissionErrorCategory;

    const DATA: &[u8] = b"{\"type\":\"FeatureCollection\",\"features\":[]}";
    const TERMS: &[u8] = b"Public domain fixture terms.";

    fn limits() -> ContextSourceLimits {
        ContextSourceLimits::new(16 * 1024, 4, 16 * 1024, 32 * 1024).expect("test limits are valid")
    }

    fn build_identity() -> ContextSourceBuildIdentity {
        ContextSourceBuildIdentity::new("fixture.context", 1, "fixture.muted", 1)
            .expect("build identity")
    }

    fn snapshot_hash(artifacts: &[(&str, &str, &[u8])]) -> String {
        let mut sorted = artifacts.to_vec();
        sorted.sort_by_key(|artifact| artifact.0);
        let mut hasher = Sha256::new();
        hasher.update(SOURCE_SNAPSHOT_SCHEMA.as_bytes());
        hasher.update([0]);
        for (id, path, bytes) in sorted {
            update_snapshot_digest(&mut hasher, id.as_bytes(), path.as_bytes(), bytes)
                .expect("fixture frame");
        }
        hex::encode(hasher.finalize())
    }

    fn inventory() -> ContextSourceInventoryV1 {
        let snapshot = snapshot_hash(&[
            ("data", "data.geojson", DATA),
            ("terms", "LICENSE.txt", TERMS),
        ]);
        ContextSourceInventoryV1 {
            schema_version: CONTEXT_SOURCE_INVENTORY_SCHEMA.to_owned(),
            inventory_id: "fixture.source-v1".to_owned(),
            source: ContextSourceRelease {
                id: "fixture.source".to_owned(),
                name: "Project-authored source fixture".to_owned(),
                release_tag: "v1.0.0".to_owned(),
                release_commit_sha1: "a".repeat(40),
                release_url: "https://example.invalid/releases/v1.0.0".to_owned(),
                canonical_url: "https://example.invalid/source".to_owned(),
                published_at_utc: "2026-08-22T12:00:00Z".to_owned(),
                retrieved_at_utc: "2026-08-22T12:00:01Z".to_owned(),
                attribution_required: false,
                citation: "Project-authored fixture.".to_owned(),
                rights: ContextRightsManifest {
                    license_expression: "LicenseRef-Project-Synthetic".to_owned(),
                    terms_url: "https://example.invalid/terms".to_owned(),
                    attribution: "Project-authored fixture.".to_owned(),
                    redistribution: "allowed".to_owned(),
                    cache: "allowed".to_owned(),
                    notice: "No external data.".to_owned(),
                },
            },
            artifacts: vec![
                ContextSourceArtifact {
                    id: "terms".to_owned(),
                    role: ROLE_TERMS.to_owned(),
                    layer_id: None,
                    theme_version: None,
                    relative_path: "LICENSE.txt".to_owned(),
                    upstream_path: "LICENSE.txt".to_owned(),
                    canonical_url:
                        "https://example.invalid/a/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/LICENSE.txt"
                            .to_owned(),
                    bytes: u64::try_from(TERMS.len()).expect("terms length"),
                    sha256: sha256(TERMS),
                    git_blob_sha1: "b".repeat(40),
                    geometry_types: Vec::new(),
                    retained_attributes: Vec::new(),
                },
                ContextSourceArtifact {
                    id: "data".to_owned(),
                    role: ROLE_DATA.to_owned(),
                    layer_id: Some("land".to_owned()),
                    theme_version: Some("1.0.0".to_owned()),
                    relative_path: "data.geojson".to_owned(),
                    upstream_path: "geojson/data.geojson".to_owned(),
                    canonical_url:
                        "https://example.invalid/a/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/geojson/data.geojson"
                            .to_owned(),
                    bytes: u64::try_from(DATA.len()).expect("data length"),
                    sha256: sha256(DATA),
                    git_blob_sha1: "c".repeat(40),
                    geometry_types: vec!["Polygon".to_owned()],
                    retained_attributes: Vec::new(),
                },
            ],
            source_snapshot_sha256: snapshot,
            build: ContextSourceBuildPlan {
                generator_id: "fixture.generator".to_owned(),
                generator_version: 1,
                format_id: "fixture.context".to_owned(),
                format_version: 1,
                style_id: "fixture.muted".to_owned(),
                style_version: 1,
                crs: CRS_EPSG_4326.to_owned(),
                axis_order: AXIS_LONGITUDE_LATITUDE.to_owned(),
                datum: DATUM_WGS84.to_owned(),
                coordinate_encoding: COORDINATE_ENCODING.to_owned(),
                coordinate_scale_per_degree: COORDINATE_SCALE_PER_DEGREE,
                feature_order: FEATURE_ORDER.to_owned(),
                layer_order: vec!["land".to_owned()],
            },
            known_limitations: vec!["Synthetic source; no geography.".to_owned()],
        }
    }

    fn policy_for(inventory: &ContextSourceInventoryV1) -> ContextSourceAdmissionPolicy {
        let source = ContextSourceIdentity::new(
            inventory.inventory_id.clone(),
            sha256(&inventory_bytes(inventory)),
            inventory.source.id.clone(),
            inventory.source.release_tag.clone(),
            inventory.source.release_commit_sha1.clone(),
            inventory.source.rights.license_expression.clone(),
            inventory.source_snapshot_sha256.clone(),
        )
        .expect("source identity");
        ContextSourceAdmissionPolicy::new(source, build_identity(), limits())
    }

    fn inventory_bytes(inventory: &ContextSourceInventoryV1) -> Vec<u8> {
        serde_json::to_vec(inventory).expect("inventory serializes")
    }

    #[test]
    fn exact_inventory_and_permutation_independent_source_bytes_are_verified() {
        let inventory = inventory();
        let bytes = inventory_bytes(&inventory);
        let admitted = admit_context_source_inventory(&bytes, &policy_for(&inventory))
            .expect("inventory admitted");
        assert_eq!(admitted.receipt().artifact_count, 2);
        assert_eq!(admitted.receipt().data_artifact_count, 1);
        assert!(!admitted.receipt().network_access);
        let inputs = [
            ContextSourceArtifactInput::new("data", "data.geojson", DATA),
            ContextSourceArtifactInput::new("terms", "LICENSE.txt", TERMS),
        ];
        let reversed = [inputs[1], inputs[0]];
        let first = verify_context_source_artifacts(&admitted, &inputs).expect("exact inputs");
        let second =
            verify_context_source_artifacts(&admitted, &reversed).expect("permuted inputs");
        assert_eq!(first.receipt(), second.receipt());
        assert_eq!(
            first.receipt().source_snapshot_sha256,
            inventory.source_snapshot_sha256
        );
        assert_eq!(first.artifacts()[0].manifest().id, "terms");
        assert_eq!(first.artifacts()[0].bytes(), TERMS);
    }

    #[test]
    fn inventory_bytes_schema_and_unknown_fields_fail_closed() {
        let inventory = inventory();
        let tight = ContextSourceLimits::new(8, 2, 128, 256).expect("tight limits");
        let policy = ContextSourceAdmissionPolicy::new(
            ContextSourceIdentity::new(
                inventory.inventory_id.clone(),
                sha256(&inventory_bytes(&inventory)),
                inventory.source.id.clone(),
                inventory.source.release_tag.clone(),
                inventory.source.release_commit_sha1.clone(),
                inventory.source.rights.license_expression.clone(),
                inventory.source_snapshot_sha256.clone(),
            )
            .expect("identity"),
            build_identity(),
            tight,
        );
        assert!(matches!(
            admit_context_source_inventory(&[b'!'; 9], &policy),
            Err(ContextAdmissionError::SourceInventoryTooLarge { .. })
        ));

        let mut future = inventory.clone();
        future.schema_version = "eew.map-context.source-inventory/2".to_owned();
        assert!(matches!(
            admit_context_source_inventory(&inventory_bytes(&future), &policy_for(&inventory)),
            Err(ContextAdmissionError::UnsupportedSchema { .. })
        ));

        let mut value = serde_json::to_value(&inventory).expect("JSON value");
        value["unexpected"] = json!(true);
        assert!(matches!(
            admit_context_source_inventory(
                &serde_json::to_vec(&value).expect("JSON bytes"),
                &policy_for(&inventory)
            ),
            Err(ContextAdmissionError::Json { .. })
        ));

        let compact = String::from_utf8(inventory_bytes(&inventory)).expect("UTF-8 JSON");
        let duplicate = compact.replace(
            "\"inventory_id\":\"fixture.source-v1\"",
            "\"inventory_id\":\"fixture.source-v1\",\"inventory_id\":\"fixture.source-v1\"",
        );
        assert!(matches!(
            admit_context_source_inventory(duplicate.as_bytes(), &policy_for(&inventory)),
            Err(ContextAdmissionError::Json { .. })
        ));
    }

    #[test]
    fn policy_identity_rights_and_build_profile_are_exact() {
        let inventory = inventory();
        let mut changed_metadata = inventory.clone();
        changed_metadata.source.citation = "Changed citation.".to_owned();
        assert!(matches!(
            admit_context_source_inventory(
                &inventory_bytes(&changed_metadata),
                &policy_for(&inventory)
            ),
            Err(ContextAdmissionError::SourceInventoryHashMismatch { .. })
        ));

        let mut wrong_source = inventory.clone();
        wrong_source.source.release_tag = "v2.0.0".to_owned();
        assert!(matches!(
            admit_context_source_inventory(
                &inventory_bytes(&wrong_source),
                &policy_for(&inventory)
            ),
            Err(ContextAdmissionError::UnsupportedValue {
                field: "source.release_tag",
                ..
            })
        ));

        let mut denied = inventory.clone();
        denied.source.rights.redistribution = "unknown".to_owned();
        assert_eq!(
            admit_context_source_inventory(&inventory_bytes(&denied), &policy_for(&inventory))
                .expect_err("rights must fail")
                .category(),
            ContextAdmissionErrorCategory::Rights
        );

        let mut wrong_build = inventory.clone();
        wrong_build.build.format_version = 2;
        assert!(matches!(
            admit_context_source_inventory(&inventory_bytes(&wrong_build), &policy_for(&inventory)),
            Err(ContextAdmissionError::UnsupportedValue {
                field: "source.build.format",
                ..
            })
        ));
    }

    #[test]
    fn artifact_roles_paths_urls_hashes_layers_and_attributes_are_strict() {
        let base = inventory();
        let mutations: [fn(&mut ContextSourceInventoryV1); 8] = [
            |value| value.artifacts[0].role = "license".to_owned(),
            |value| value.artifacts[0].layer_id = Some("terms".to_owned()),
            |value| value.artifacts[1].relative_path = "../data.geojson".to_owned(),
            |value| value.artifacts[1].canonical_url = "https://example.invalid/data".to_owned(),
            |value| value.artifacts[1].git_blob_sha1 = "A".repeat(40),
            |value| value.artifacts[1].geometry_types = vec!["GeometryCollection".to_owned()],
            |value| value.artifacts[1].retained_attributes = vec!["bad-name".to_owned()],
            |value| value.build.layer_order = vec!["water".to_owned()],
        ];
        for mutate in mutations {
            let mut candidate = base.clone();
            mutate(&mut candidate);
            assert!(
                admit_context_source_inventory(&inventory_bytes(&candidate), &policy_for(&base))
                    .is_err()
            );
        }
    }

    #[test]
    fn configured_and_declared_source_resource_limits_fail_closed() {
        assert!(ContextSourceLimits::new(0, 1, 1, 1).is_err());
        assert!(ContextSourceLimits::new(1, HARD_MAX_SOURCE_ARTIFACTS + 1, 1, 1).is_err());
        assert!(ContextSourceLimits::new(1, 1, 2, 1).is_err());

        let base = inventory();
        let mut too_large = base.clone();
        too_large.artifacts[1].bytes = limits().max_artifact_bytes() + 1;
        assert!(matches!(
            admit_context_source_inventory(&inventory_bytes(&too_large), &policy_for(&base)),
            Err(ContextAdmissionError::ResourceLimit { .. })
        ));
    }

    #[test]
    fn missing_extra_path_size_hash_and_snapshot_faults_are_typed() {
        let inventory = inventory();
        let admitted =
            admit_context_source_inventory(&inventory_bytes(&inventory), &policy_for(&inventory))
                .expect("inventory admitted");
        let one = [ContextSourceArtifactInput::new(
            "data",
            "data.geojson",
            DATA,
        )];
        assert!(matches!(
            verify_context_source_artifacts(&admitted, &one),
            Err(ContextAdmissionError::SourceArtifactCountMismatch { .. })
        ));

        let extra = [
            ContextSourceArtifactInput::new("data", "data.geojson", DATA),
            ContextSourceArtifactInput::new("extra", "LICENSE.txt", TERMS),
        ];
        assert!(matches!(
            verify_context_source_artifacts(&admitted, &extra),
            Err(ContextAdmissionError::UnexpectedSourceArtifact { .. })
        ));

        let wrong_path = [
            ContextSourceArtifactInput::new("data", "other.geojson", DATA),
            ContextSourceArtifactInput::new("terms", "LICENSE.txt", TERMS),
        ];
        assert!(matches!(
            verify_context_source_artifacts(&admitted, &wrong_path),
            Err(ContextAdmissionError::SourceArtifactPathMismatch { .. })
        ));

        let short = [
            ContextSourceArtifactInput::new("data", "data.geojson", &DATA[..DATA.len() - 1]),
            ContextSourceArtifactInput::new("terms", "LICENSE.txt", TERMS),
        ];
        assert!(matches!(
            verify_context_source_artifacts(&admitted, &short),
            Err(ContextAdmissionError::SourceArtifactSizeMismatch { .. })
        ));

        let mut corrupt = DATA.to_vec();
        corrupt[0] ^= 1;
        let wrong_hash = [
            ContextSourceArtifactInput::new("data", "data.geojson", &corrupt),
            ContextSourceArtifactInput::new("terms", "LICENSE.txt", TERMS),
        ];
        assert!(matches!(
            verify_context_source_artifacts(&admitted, &wrong_hash),
            Err(ContextAdmissionError::SourceArtifactHashMismatch { .. })
        ));

        let mut wrong_snapshot = inventory.clone();
        wrong_snapshot.source_snapshot_sha256 = "d".repeat(64);
        let policy = policy_for(&wrong_snapshot);
        let admitted = admit_context_source_inventory(&inventory_bytes(&wrong_snapshot), &policy)
            .expect("self-consistent inventory identity admits");
        let exact = [
            ContextSourceArtifactInput::new("data", "data.geojson", DATA),
            ContextSourceArtifactInput::new("terms", "LICENSE.txt", TERMS),
        ];
        assert!(matches!(
            verify_context_source_artifacts(&admitted, &exact),
            Err(ContextAdmissionError::SourceSnapshotHashMismatch { .. })
        ));
    }

    #[test]
    fn source_inventory_and_verifier_contain_no_io_surface() {
        let source = include_str!("source.rs");
        let production = source
            .split("#[cfg(test)]")
            .next()
            .expect("tests follow production code");
        for forbidden in [
            "std::fs",
            "tokio::fs",
            "TcpStream",
            "UdpSocket",
            "reqwest",
            "ureq",
        ] {
            assert!(
                !production.contains(forbidden),
                "found I/O surface {forbidden}"
            );
        }
    }

    proptest! {
        #[test]
        fn arbitrary_bounded_inventory_bytes_never_escape_as_a_panic(
            data in prop::collection::vec(any::<u8>(), 0..(HARD_MAX_SOURCE_INVENTORY_BYTES + 128))
        ) {
            let inventory = inventory();
            let _result = admit_context_source_inventory(&data, &policy_for(&inventory));
        }
    }

    #[test]
    fn strict_deserialization_rejects_unknown_nested_fields() {
        let inventory = inventory();
        let mut value: Value = serde_json::to_value(&inventory).expect("JSON value");
        value["source"]["rights"]["unexpected"] = json!(true);
        assert!(matches!(
            admit_context_source_inventory(
                &serde_json::to_vec(&value).expect("JSON bytes"),
                &policy_for(&inventory)
            ),
            Err(ContextAdmissionError::Json { .. })
        ));
    }
}
