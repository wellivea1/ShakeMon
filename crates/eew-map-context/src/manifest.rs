use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use time::{OffsetDateTime, UtcOffset, format_description::well_known::Rfc3339};

use crate::ContextAdmissionError;

/// Current context-manifest schema.
pub const CONTEXT_MANIFEST_SCHEMA: &str = "eew.map-context.manifest/1";
/// Stable machine-readable admission-receipt schema.
pub const ADMISSION_RECEIPT_SCHEMA: &str = "eew.map-context.admission-receipt/1";

/// Hard pre-parse ceiling for one context manifest (64 KiB).
pub const HARD_MAX_CONTEXT_MANIFEST_BYTES: usize = 64 * 1024;
/// Hard verification ceiling for one immutable style definition (64 KiB).
pub const HARD_MAX_CONTEXT_STYLE_BYTES: usize = 64 * 1024;
/// Hard ceiling for one compressed or uncompressed package (512 MiB).
pub const HARD_MAX_CONTEXT_PACKAGE_BYTES: u64 = 512 * 1024 * 1024;
/// Hard ceiling for bytes materialized after decoding (1 GiB).
pub const HARD_MAX_CONTEXT_DECOMPRESSED_BYTES: u64 = 1024 * 1024 * 1024;
/// Hard ceiling for admitted context features.
pub const HARD_MAX_CONTEXT_FEATURES: u64 = 2_000_000;
/// Hard ceiling for admitted geometry points.
pub const HARD_MAX_CONTEXT_POINTS: u64 = 20_000_000;
/// Hard ceiling for label candidates before deterministic culling.
pub const HARD_MAX_CONTEXT_LABEL_CANDIDATES: u64 = 250_000;
/// Hard ceiling for local storage reserved by one package (1 GiB).
pub const HARD_MAX_CONTEXT_STORAGE_BYTES: u64 = 1024 * 1024 * 1024;

/// Maximum number of context layers declared by one manifest.
pub const MAX_CONTEXT_LAYERS: usize = 32;
/// Maximum retained attributes declared by one layer.
pub const MAX_CONTEXT_ATTRIBUTES_PER_LAYER: usize = 32;
/// Maximum citations attached to one source snapshot.
pub const MAX_CONTEXT_CITATIONS: usize = 16;
/// Maximum explicit limitations carried by one manifest.
pub const MAX_CONTEXT_KNOWN_LIMITATIONS: usize = 32;

const MAX_IDENTIFIER_BYTES: usize = 128;
const MAX_NAME_BYTES: usize = 256;
const MAX_VERSION_BYTES: usize = 128;
const MAX_URL_BYTES: usize = 2_048;
const MAX_ATTRIBUTION_BYTES: usize = 4_096;
const MAX_CITATION_BYTES: usize = 1_024;
const MAX_LIMITATION_BYTES: usize = 1_024;
const MAX_PATH_BYTES: usize = 512;
const MAX_ATTRIBUTE_BYTES: usize = 64;
const MAX_TOTAL_ATTRIBUTES: usize = 256;
const MAX_ZOOM: u8 = 24;

const CRS_EPSG_4326: &str = "EPSG:4326";
const AXIS_LONGITUDE_LATITUDE: &str = "longitude_latitude";
const DATUM_WGS84: &str = "WGS84";
const ANTI_MERIDIAN_NO_WRAP: &str = "no_wrap";
const TILE_MATRIX_NONE: &str = "none";
const LOCATION_BUNDLED_FILE: &str = "bundled_file";
const COMPRESSION_NONE: &str = "none";
const RIGHTS_ALLOWED: &str = "allowed";

const ALLOWED_LAYER_KINDS: [&str; 5] = [
    "land",
    "water",
    "coastline",
    "administrative_boundary",
    "place",
];

/// Caller-selected ceilings bounded by crate-level hard maxima.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ContextAdmissionLimits {
    max_manifest_bytes: usize,
    max_package_bytes: u64,
    max_decompressed_bytes: u64,
    max_features: u64,
    max_points: u64,
    max_label_candidates: u64,
    max_storage_bytes: u64,
}

impl ContextAdmissionLimits {
    /// Constructs explicit admission ceilings.
    pub fn new(
        max_manifest_bytes: usize,
        max_package_bytes: u64,
        max_decompressed_bytes: u64,
        max_features: u64,
        max_points: u64,
        max_label_candidates: u64,
        max_storage_bytes: u64,
    ) -> Result<Self, ContextAdmissionError> {
        let hard_manifest_bytes = u64::try_from(HARD_MAX_CONTEXT_MANIFEST_BYTES).map_err(|_| {
            ContextAdmissionError::InvalidField {
                field: "hard_max_context_manifest_bytes",
                requirement: "must fit an unsigned 64-bit count",
            }
        })?;
        require_policy_limit(
            "policy.max_manifest_bytes",
            u64::try_from(max_manifest_bytes).map_err(|_| ContextAdmissionError::InvalidField {
                field: "policy.max_manifest_bytes",
                requirement: "must fit an unsigned 64-bit count",
            })?,
            hard_manifest_bytes,
            false,
        )?;
        require_policy_limit(
            "policy.max_package_bytes",
            max_package_bytes,
            HARD_MAX_CONTEXT_PACKAGE_BYTES,
            false,
        )?;
        require_policy_limit(
            "policy.max_decompressed_bytes",
            max_decompressed_bytes,
            HARD_MAX_CONTEXT_DECOMPRESSED_BYTES,
            false,
        )?;
        require_policy_limit(
            "policy.max_features",
            max_features,
            HARD_MAX_CONTEXT_FEATURES,
            false,
        )?;
        require_policy_limit(
            "policy.max_points",
            max_points,
            HARD_MAX_CONTEXT_POINTS,
            false,
        )?;
        require_policy_limit(
            "policy.max_label_candidates",
            max_label_candidates,
            HARD_MAX_CONTEXT_LABEL_CANDIDATES,
            true,
        )?;
        require_policy_limit(
            "policy.max_storage_bytes",
            max_storage_bytes,
            HARD_MAX_CONTEXT_STORAGE_BYTES,
            false,
        )?;
        if max_decompressed_bytes < max_package_bytes {
            return Err(ContextAdmissionError::InvalidField {
                field: "policy.max_decompressed_bytes",
                requirement: "must be at least policy.max_package_bytes",
            });
        }
        if max_storage_bytes < max_package_bytes {
            return Err(ContextAdmissionError::InvalidField {
                field: "policy.max_storage_bytes",
                requirement: "must be at least policy.max_package_bytes",
            });
        }
        if max_points < max_features {
            return Err(ContextAdmissionError::InvalidField {
                field: "policy.max_points",
                requirement: "must be at least policy.max_features",
            });
        }

        Ok(Self {
            max_manifest_bytes,
            max_package_bytes,
            max_decompressed_bytes,
            max_features,
            max_points,
            max_label_candidates,
            max_storage_bytes,
        })
    }

    /// Pre-parse manifest byte ceiling.
    #[must_use]
    pub const fn max_manifest_bytes(self) -> usize {
        self.max_manifest_bytes
    }

    /// Exact package byte ceiling.
    #[must_use]
    pub const fn max_package_bytes(self) -> u64 {
        self.max_package_bytes
    }

    /// Decoded byte ceiling.
    #[must_use]
    pub const fn max_decompressed_bytes(self) -> u64 {
        self.max_decompressed_bytes
    }

    /// Feature-count ceiling.
    #[must_use]
    pub const fn max_features(self) -> u64 {
        self.max_features
    }

    /// Geometry-point ceiling.
    #[must_use]
    pub const fn max_points(self) -> u64 {
        self.max_points
    }

    /// Label-candidate ceiling.
    #[must_use]
    pub const fn max_label_candidates(self) -> u64 {
        self.max_label_candidates
    }

    /// Local-storage ceiling.
    #[must_use]
    pub const fn max_storage_bytes(self) -> u64 {
        self.max_storage_bytes
    }
}

/// Exact package format and style admitted by one caller.
///
/// A policy deliberately admits one format/style pair. Supporting another pair
/// requires another explicit policy rather than accepting arbitrary manifest
/// strings.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContextAdmissionPolicy {
    format_id: String,
    format_version: u16,
    style_id: String,
    style_version: u16,
    limits: ContextAdmissionLimits,
}

impl ContextAdmissionPolicy {
    /// Constructs an explicit fail-closed policy.
    pub fn new(
        format_id: impl Into<String>,
        format_version: u16,
        style_id: impl Into<String>,
        style_version: u16,
        limits: ContextAdmissionLimits,
    ) -> Result<Self, ContextAdmissionError> {
        let format_id = format_id.into();
        let style_id = style_id.into();
        validate_identifier("policy.format_id", &format_id, MAX_IDENTIFIER_BYTES)?;
        validate_identifier("policy.style_id", &style_id, MAX_IDENTIFIER_BYTES)?;
        if format_version == 0 {
            return Err(ContextAdmissionError::InvalidField {
                field: "policy.format_version",
                requirement: "must be at least 1",
            });
        }
        if style_version == 0 {
            return Err(ContextAdmissionError::InvalidField {
                field: "policy.style_version",
                requirement: "must be at least 1",
            });
        }
        Ok(Self {
            format_id,
            format_version,
            style_id,
            style_version,
            limits,
        })
    }

    /// Caller-selected resource ceilings.
    #[must_use]
    pub const fn limits(&self) -> ContextAdmissionLimits {
        self.limits
    }
}

/// Untrusted version-1 source/style/package manifest.
///
/// Public fields make project-owned generators straightforward; only
/// [`AdmittedContextManifest`] represents accepted input.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextManifestV1 {
    /// Exact schema identity.
    pub schema_version: String,
    /// Stable manifest identity independent of its exact byte hash.
    pub manifest_id: String,
    /// Source snapshot and rights.
    pub source: ContextSourceManifest,
    /// Style identity and layer order.
    pub style: ContextStyleManifest,
    /// Immutable local package identity.
    pub package: ContextPackageManifest,
    /// CRS, bounds, zoom, and tile-matrix declaration.
    pub spatial: ContextSpatialManifest,
    /// Declared feature layers.
    pub layers: Vec<ContextLayerManifest>,
    /// Maximum work this package may cause after admission.
    pub resources: ContextResourceManifest,
    /// Project build lineage.
    pub build: ContextBuildManifest,
    /// Explicit source/package limitations.
    pub known_limitations: Vec<String>,
}

/// Versioned source snapshot and legal disposition.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextSourceManifest {
    /// Stable project source identity.
    pub id: String,
    /// Human-readable source name.
    pub name: String,
    /// Exact upstream release or snapshot version.
    pub data_version: String,
    /// Hash of the immutable source-input inventory used by the build.
    pub snapshot_sha256: String,
    /// Canonical descriptive source URL; never fetched by this crate.
    pub canonical_url: String,
    /// UTC retrieval timestamp for the source snapshot.
    pub retrieved_at_utc: String,
    /// License, attribution, redistribution, and cache terms.
    pub rights: ContextRightsManifest,
    /// Required citations or source identifiers.
    pub citations: Vec<String>,
}

/// Rights required before an artifact may be bundled and cached.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextRightsManifest {
    /// SPDX expression or a documented `LicenseRef-*`; never `UNKNOWN`.
    pub license_expression: String,
    /// Canonical terms URL.
    pub terms_url: String,
    /// Persistent attribution shown with the map and in exports.
    pub attribution: String,
    /// Must be `allowed` for this bundled-offline schema.
    pub redistribution: String,
    /// Must be `allowed` for this bundled-offline schema.
    pub cache: String,
    /// Additional bounded rights/notice text.
    pub notice: String,
}

/// Project style identity plus complete deterministic layer order.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextStyleManifest {
    /// Stable style identity.
    pub id: String,
    /// Style contract version.
    pub version: u16,
    /// Hash of the immutable style definition.
    pub definition_sha256: String,
    /// Every declared layer exactly once, bottom to top.
    pub layer_order: Vec<String>,
}

/// Immutable package identity and local resolution path.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextPackageManifest {
    /// Decoder family selected explicitly by the caller policy.
    pub format_id: String,
    /// Decoder-family version selected by the caller policy.
    pub format_version: u16,
    /// Only a bundled relative file is accepted by schema 1.
    pub location: ContextPackageLocation,
    /// Exact package SHA-256.
    pub sha256: String,
    /// Exact package byte count, checked again when bytes are loaded.
    pub bytes: u64,
    /// Encoding compression; schema 1 accepts only `none`.
    pub compression: String,
}

/// Local package location; no endpoint or platform path is accepted.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextPackageLocation {
    /// Must be `bundled_file`.
    pub kind: String,
    /// Portable safe relative path using `/` separators.
    pub relative_path: String,
}

/// Spatial interpretation shared by all package layers.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextSpatialManifest {
    /// Coordinate reference system; schema 1 accepts only `EPSG:4326`.
    pub crs: String,
    /// Coordinate tuple order; schema 1 requires longitude then latitude.
    pub axis_order: String,
    /// Datum/reference frame; schema 1 requires `WGS84`.
    pub datum: String,
    /// Geographic extent.
    pub bounds: ContextBounds,
    /// Schema 1 requires `no_wrap` and rejects crossing bounds.
    pub antimeridian: String,
    /// Schema 1 admits an untiled package only.
    pub tile_matrix: String,
    /// Lowest declared visibility zoom.
    pub min_zoom: u8,
    /// Highest declared visibility zoom.
    pub max_zoom: u8,
}

/// Non-wrapping longitude/latitude bounds.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextBounds {
    /// Western longitude.
    pub west_longitude_deg: f64,
    /// Southern latitude.
    pub south_latitude_deg: f64,
    /// Eastern longitude.
    pub east_longitude_deg: f64,
    /// Northern latitude.
    pub north_latitude_deg: f64,
}

/// One source layer and the attributes retained in the package.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextLayerManifest {
    /// Stable layer identity.
    pub id: String,
    /// Land, water, coastline, administrative boundary, or place.
    pub kind: String,
    /// Lowest visibility zoom.
    pub min_zoom: u8,
    /// Highest visibility zoom.
    pub max_zoom: u8,
    /// Exact retained attribute names.
    pub attributes: Vec<String>,
}

/// Declared upper bounds checked again by the future package loader.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextResourceManifest {
    /// Maximum package bytes the manifest authorizes.
    pub max_package_bytes: u64,
    /// Maximum bytes after decoding/decompression.
    pub max_decompressed_bytes: u64,
    /// Maximum decoded feature count.
    pub max_features: u64,
    /// Maximum decoded geometry-point count.
    pub max_points: u64,
    /// Maximum label candidates before deterministic culling.
    pub max_label_candidates: u64,
    /// Maximum local storage reserved for the package/cache.
    pub max_storage_bytes: u64,
    /// Must be zero in the bundled-offline schema.
    pub max_network_requests: u32,
    /// Must be zero in the bundled-offline schema.
    pub max_network_bytes: u64,
}

/// Deterministic project build lineage for the derived package.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextBuildManifest {
    /// Stable generator identity.
    pub generator_id: String,
    /// Exact generator version or commit.
    pub generator_version: String,
    /// UTC package-generation timestamp.
    pub generated_at_utc: String,
    /// Hash of normalized build/filter parameters.
    pub parameters_sha256: String,
}

#[derive(Deserialize)]
struct ManifestVersionProbe {
    schema_version: String,
}

/// Stable, value-free summary of one successful admission.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ContextAdmissionReceipt {
    /// Receipt schema identity.
    pub schema_version: &'static str,
    /// Stable manifest identity.
    pub manifest_id: String,
    /// SHA-256 of the exact admitted manifest bytes.
    pub manifest_sha256: String,
    /// Source snapshot identity.
    pub source_id: String,
    /// Source snapshot hash.
    pub source_snapshot_sha256: String,
    /// Style identity.
    pub style_id: String,
    /// Package format identity.
    pub format_id: String,
    /// Package hash expected by the later byte loader.
    pub package_sha256: String,
    /// Exact declared package byte count.
    pub package_bytes: u64,
    /// CRS identity.
    pub crs: String,
    /// Number of declared layers.
    pub layer_count: u32,
    /// Network access admitted by this schema; always false.
    pub network_access: bool,
}

/// A manifest that passed every schema, rights, profile, and resource check.
#[derive(Clone, Debug, PartialEq)]
pub struct AdmittedContextManifest {
    manifest: ContextManifestV1,
    receipt: ContextAdmissionReceipt,
}

impl AdmittedContextManifest {
    /// Validated source/style/package declaration.
    #[must_use]
    pub const fn manifest(&self) -> &ContextManifestV1 {
        &self.manifest
    }

    /// Stable value-free admission summary.
    #[must_use]
    pub const fn receipt(&self) -> &ContextAdmissionReceipt {
        &self.receipt
    }
}

/// Exact immutable package bytes verified against an admitted manifest.
#[derive(Debug)]
pub struct VerifiedContextPackage<'a> {
    admitted: &'a AdmittedContextManifest,
    bytes: &'a [u8],
}

/// Exact immutable style bytes verified against an admitted manifest.
#[derive(Debug)]
pub struct VerifiedContextStyle<'a> {
    admitted: &'a AdmittedContextManifest,
    bytes: &'a [u8],
}

impl VerifiedContextStyle<'_> {
    /// The manifest and policy result that authorized these bytes.
    #[must_use]
    pub const fn admitted_manifest(&self) -> &AdmittedContextManifest {
        self.admitted
    }

    /// Exact hash-verified style definition bytes.
    #[must_use]
    pub const fn bytes(&self) -> &[u8] {
        self.bytes
    }
}

impl VerifiedContextPackage<'_> {
    /// The manifest and policy result that authorized these bytes.
    #[must_use]
    pub const fn admitted_manifest(&self) -> &AdmittedContextManifest {
        self.admitted
    }

    /// Exact size/hash-verified bytes for a later bounded decoder.
    #[must_use]
    pub const fn bytes(&self) -> &[u8] {
        self.bytes
    }
}

/// Parses and admits one untrusted source/style/package manifest.
///
/// This validates metadata only. A caller must pass actual package bytes through
/// [`verify_context_package_bytes`] before a later bounded decoder interprets
/// any feature.
pub fn admit_context_manifest(
    bytes: &[u8],
    policy: &ContextAdmissionPolicy,
) -> Result<AdmittedContextManifest, ContextAdmissionError> {
    if bytes.len() > policy.limits.max_manifest_bytes {
        return Err(ContextAdmissionError::ManifestTooLarge {
            actual: bytes.len(),
            maximum: policy.limits.max_manifest_bytes,
        });
    }
    let probe: ManifestVersionProbe =
        serde_json::from_slice(bytes).map_err(|source| ContextAdmissionError::Json {
            stage: "context manifest version",
            source,
        })?;
    if probe.schema_version != CONTEXT_MANIFEST_SCHEMA {
        return Err(ContextAdmissionError::UnsupportedSchema {
            found: probe.schema_version,
            supported: CONTEXT_MANIFEST_SCHEMA,
        });
    }
    let manifest: ContextManifestV1 =
        serde_json::from_slice(bytes).map_err(|source| ContextAdmissionError::Json {
            stage: "context manifest",
            source,
        })?;
    validate_manifest(&manifest, policy)?;

    let layer_count =
        u32::try_from(manifest.layers.len()).map_err(|_| ContextAdmissionError::InvalidField {
            field: "layers",
            requirement: "count must fit an unsigned 32-bit receipt field",
        })?;
    let receipt = ContextAdmissionReceipt {
        schema_version: ADMISSION_RECEIPT_SCHEMA,
        manifest_id: manifest.manifest_id.clone(),
        manifest_sha256: sha256(bytes),
        source_id: manifest.source.id.clone(),
        source_snapshot_sha256: manifest.source.snapshot_sha256.clone(),
        style_id: manifest.style.id.clone(),
        format_id: manifest.package.format_id.clone(),
        package_sha256: manifest.package.sha256.clone(),
        package_bytes: manifest.package.bytes,
        crs: manifest.spatial.crs.clone(),
        layer_count,
        network_access: false,
    };
    Ok(AdmittedContextManifest { manifest, receipt })
}

/// Verifies immutable package bytes before any format-specific decoding.
///
/// Length is checked before hashing, so an oversized or truncated object does
/// not consume decoder work. This function performs no file or network I/O and
/// does not interpret one byte of package geometry.
pub fn verify_context_package_bytes<'a>(
    admitted: &'a AdmittedContextManifest,
    bytes: &'a [u8],
) -> Result<VerifiedContextPackage<'a>, ContextAdmissionError> {
    let observed = u64::try_from(bytes.len()).map_err(|_| ContextAdmissionError::InvalidField {
        field: "package.actual_bytes",
        requirement: "count must fit an unsigned 64-bit field",
    })?;
    let expected = admitted.manifest.package.bytes;
    if observed != expected {
        return Err(ContextAdmissionError::PackageSizeMismatch { expected, observed });
    }
    let observed_hash = sha256(bytes);
    if observed_hash != admitted.manifest.package.sha256 {
        return Err(ContextAdmissionError::PackageHashMismatch {
            expected: admitted.manifest.package.sha256.clone(),
            observed: observed_hash,
        });
    }
    Ok(VerifiedContextPackage { admitted, bytes })
}

/// Verifies exact immutable style bytes before a renderer interprets them.
///
/// This byte-only gate deliberately does not define renderer tokens. The style
/// schema and its semantics remain independently versioned, while this gate
/// ensures the caller cannot silently substitute another definition under an
/// admitted manifest identity.
pub fn verify_context_style_bytes<'a>(
    admitted: &'a AdmittedContextManifest,
    bytes: &'a [u8],
) -> Result<VerifiedContextStyle<'a>, ContextAdmissionError> {
    if bytes.len() > HARD_MAX_CONTEXT_STYLE_BYTES {
        return Err(ContextAdmissionError::StyleTooLarge {
            actual: bytes.len(),
            maximum: HARD_MAX_CONTEXT_STYLE_BYTES,
        });
    }
    let observed = sha256(bytes);
    if observed != admitted.manifest.style.definition_sha256 {
        return Err(ContextAdmissionError::StyleHashMismatch {
            expected: admitted.manifest.style.definition_sha256.clone(),
            observed,
        });
    }
    Ok(VerifiedContextStyle { admitted, bytes })
}

fn validate_manifest(
    manifest: &ContextManifestV1,
    policy: &ContextAdmissionPolicy,
) -> Result<(), ContextAdmissionError> {
    validate_identifier("manifest_id", &manifest.manifest_id, MAX_IDENTIFIER_BYTES)?;
    validate_source(&manifest.source)?;
    validate_style(&manifest.style, policy)?;
    validate_package(&manifest.package, policy)?;
    validate_spatial(&manifest.spatial)?;
    validate_layers(&manifest.layers, &manifest.spatial, &manifest.style)?;
    validate_resources(&manifest.resources, &manifest.package, policy.limits)?;
    validate_build(&manifest.build, &manifest.source.retrieved_at_utc)?;
    validate_bounded_text_collection(
        "known_limitations",
        &manifest.known_limitations,
        MAX_CONTEXT_KNOWN_LIMITATIONS,
        MAX_LIMITATION_BYTES,
        false,
    )?;
    Ok(())
}

fn validate_source(source: &ContextSourceManifest) -> Result<(), ContextAdmissionError> {
    validate_identifier("source.id", &source.id, MAX_IDENTIFIER_BYTES)?;
    validate_text("source.name", &source.name, MAX_NAME_BYTES, false)?;
    validate_text(
        "source.data_version",
        &source.data_version,
        MAX_VERSION_BYTES,
        false,
    )?;
    validate_sha256("source.snapshot_sha256", &source.snapshot_sha256)?;
    validate_https_url("source.canonical_url", &source.canonical_url)?;
    let _retrieved = parse_utc("source.retrieved_at_utc", &source.retrieved_at_utc)?;
    validate_rights(&source.rights)?;
    validate_bounded_text_collection(
        "source.citations",
        &source.citations,
        MAX_CONTEXT_CITATIONS,
        MAX_CITATION_BYTES,
        true,
    )
}

pub(crate) fn validate_rights(rights: &ContextRightsManifest) -> Result<(), ContextAdmissionError> {
    validate_text(
        "source.rights.license_expression",
        &rights.license_expression,
        MAX_NAME_BYTES,
        false,
    )?;
    if rights.license_expression.eq_ignore_ascii_case("unknown") {
        return Err(ContextAdmissionError::RightsNotAllowed {
            field: "source.rights.license_expression",
            observed: rights.license_expression.clone(),
        });
    }
    validate_https_url("source.rights.terms_url", &rights.terms_url)?;
    validate_text(
        "source.rights.attribution",
        &rights.attribution,
        MAX_ATTRIBUTION_BYTES,
        false,
    )?;
    require_right_allowed("source.rights.redistribution", &rights.redistribution)?;
    require_right_allowed("source.rights.cache", &rights.cache)?;
    validate_text(
        "source.rights.notice",
        &rights.notice,
        MAX_ATTRIBUTION_BYTES,
        true,
    )
}

fn validate_style(
    style: &ContextStyleManifest,
    policy: &ContextAdmissionPolicy,
) -> Result<(), ContextAdmissionError> {
    validate_identifier("style.id", &style.id, MAX_IDENTIFIER_BYTES)?;
    if style.id != policy.style_id || style.version != policy.style_version {
        return Err(ContextAdmissionError::UnsupportedValue {
            field: "style",
            observed: format!("{}@{}", style.id, style.version),
            supported: format!("{}@{}", policy.style_id, policy.style_version),
        });
    }
    validate_sha256("style.definition_sha256", &style.definition_sha256)?;
    if style.layer_order.is_empty() || style.layer_order.len() > MAX_CONTEXT_LAYERS {
        return Err(ContextAdmissionError::InvalidField {
            field: "style.layer_order",
            requirement: "must contain between 1 and 32 layer identities",
        });
    }
    let mut seen = BTreeSet::new();
    for layer_id in &style.layer_order {
        validate_identifier("style.layer_order[]", layer_id, MAX_IDENTIFIER_BYTES)?;
        if !seen.insert(layer_id.as_str()) {
            return Err(ContextAdmissionError::DuplicateValue {
                field: "style.layer_order",
                value: layer_id.clone(),
            });
        }
    }
    Ok(())
}

fn validate_package(
    package: &ContextPackageManifest,
    policy: &ContextAdmissionPolicy,
) -> Result<(), ContextAdmissionError> {
    validate_identifier(
        "package.format_id",
        &package.format_id,
        MAX_IDENTIFIER_BYTES,
    )?;
    if package.format_id != policy.format_id || package.format_version != policy.format_version {
        return Err(ContextAdmissionError::UnsupportedValue {
            field: "package.format",
            observed: format!("{}@{}", package.format_id, package.format_version),
            supported: format!("{}@{}", policy.format_id, policy.format_version),
        });
    }
    require_exact_value(
        "package.location.kind",
        &package.location.kind,
        LOCATION_BUNDLED_FILE,
    )?;
    validate_relative_path(&package.location.relative_path)?;
    validate_sha256("package.sha256", &package.sha256)?;
    if package.bytes == 0 {
        return Err(ContextAdmissionError::InvalidField {
            field: "package.bytes",
            requirement: "must be at least one byte",
        });
    }
    require_exact_value(
        "package.compression",
        &package.compression,
        COMPRESSION_NONE,
    )
}

fn validate_spatial(spatial: &ContextSpatialManifest) -> Result<(), ContextAdmissionError> {
    require_exact_value("spatial.crs", &spatial.crs, CRS_EPSG_4326)?;
    require_exact_value(
        "spatial.axis_order",
        &spatial.axis_order,
        AXIS_LONGITUDE_LATITUDE,
    )?;
    require_exact_value("spatial.datum", &spatial.datum, DATUM_WGS84)?;
    require_exact_value(
        "spatial.antimeridian",
        &spatial.antimeridian,
        ANTI_MERIDIAN_NO_WRAP,
    )?;
    require_exact_value(
        "spatial.tile_matrix",
        &spatial.tile_matrix,
        TILE_MATRIX_NONE,
    )?;
    validate_zoom_range("spatial", spatial.min_zoom, spatial.max_zoom)?;
    validate_bounds(spatial.bounds)
}

fn validate_bounds(bounds: ContextBounds) -> Result<(), ContextAdmissionError> {
    if !bounds.west_longitude_deg.is_finite()
        || !bounds.east_longitude_deg.is_finite()
        || bounds.west_longitude_deg < -180.0
        || bounds.east_longitude_deg > 180.0
        || bounds.east_longitude_deg <= bounds.west_longitude_deg
    {
        return Err(ContextAdmissionError::InvalidField {
            field: "spatial.bounds.longitude",
            requirement: "must be finite, ordered, non-wrapping, and within [-180, 180] degrees",
        });
    }
    if !bounds.south_latitude_deg.is_finite()
        || !bounds.north_latitude_deg.is_finite()
        || bounds.south_latitude_deg < -90.0
        || bounds.north_latitude_deg > 90.0
        || bounds.north_latitude_deg <= bounds.south_latitude_deg
    {
        return Err(ContextAdmissionError::InvalidField {
            field: "spatial.bounds.latitude",
            requirement: "must be finite, ordered, and within [-90, 90] degrees",
        });
    }
    Ok(())
}

fn validate_layers(
    layers: &[ContextLayerManifest],
    spatial: &ContextSpatialManifest,
    style: &ContextStyleManifest,
) -> Result<(), ContextAdmissionError> {
    if layers.is_empty() || layers.len() > MAX_CONTEXT_LAYERS {
        return Err(ContextAdmissionError::InvalidField {
            field: "layers",
            requirement: "must contain between 1 and 32 layers",
        });
    }
    let mut ids = BTreeSet::new();
    let mut total_attributes = 0_usize;
    for layer in layers {
        validate_identifier("layers[].id", &layer.id, MAX_IDENTIFIER_BYTES)?;
        if !ids.insert(layer.id.as_str()) {
            return Err(ContextAdmissionError::DuplicateValue {
                field: "layers[].id",
                value: layer.id.clone(),
            });
        }
        if !ALLOWED_LAYER_KINDS.contains(&layer.kind.as_str()) {
            return Err(ContextAdmissionError::UnsupportedValue {
                field: "layers[].kind",
                observed: layer.kind.clone(),
                supported: ALLOWED_LAYER_KINDS.join("|"),
            });
        }
        validate_zoom_range("layers[]", layer.min_zoom, layer.max_zoom)?;
        if layer.min_zoom < spatial.min_zoom || layer.max_zoom > spatial.max_zoom {
            return Err(ContextAdmissionError::InvalidField {
                field: "layers[].zoom",
                requirement: "must lie inside the spatial zoom range",
            });
        }
        if layer.attributes.len() > MAX_CONTEXT_ATTRIBUTES_PER_LAYER {
            return Err(ContextAdmissionError::ResourceLimit {
                resource: "attributes_per_layer",
                declared: usize_as_u64(layer.attributes.len())?,
                maximum: usize_as_u64(MAX_CONTEXT_ATTRIBUTES_PER_LAYER)?,
            });
        }
        total_attributes = total_attributes.checked_add(layer.attributes.len()).ok_or(
            ContextAdmissionError::ResourceLimit {
                resource: "total_attributes",
                declared: u64::MAX,
                maximum: usize_as_u64(MAX_TOTAL_ATTRIBUTES)?,
            },
        )?;
        let mut attributes = BTreeSet::new();
        for attribute in &layer.attributes {
            validate_attribute(attribute)?;
            if !attributes.insert(attribute.as_str()) {
                return Err(ContextAdmissionError::DuplicateValue {
                    field: "layers[].attributes",
                    value: attribute.clone(),
                });
            }
        }
    }
    if total_attributes > MAX_TOTAL_ATTRIBUTES {
        return Err(ContextAdmissionError::ResourceLimit {
            resource: "total_attributes",
            declared: usize_as_u64(total_attributes)?,
            maximum: usize_as_u64(MAX_TOTAL_ATTRIBUTES)?,
        });
    }

    for style_layer in &style.layer_order {
        if !ids.contains(style_layer.as_str()) {
            return Err(ContextAdmissionError::MissingReference {
                field: "style.layer_order",
                value: style_layer.clone(),
            });
        }
    }
    if style.layer_order.len() != ids.len() {
        let missing = ids
            .iter()
            .find(|layer_id| !style.layer_order.iter().any(|value| value == **layer_id))
            .copied()
            .unwrap_or("unknown");
        return Err(ContextAdmissionError::MissingReference {
            field: "style.layer_order",
            value: missing.to_owned(),
        });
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
            field: "layers[].attributes[]",
            requirement: "must be a bounded ASCII attribute token",
        });
    }
    Ok(())
}

fn validate_resources(
    resources: &ContextResourceManifest,
    package: &ContextPackageManifest,
    policy: ContextAdmissionLimits,
) -> Result<(), ContextAdmissionError> {
    require_nonzero("resources.max_package_bytes", resources.max_package_bytes)?;
    require_nonzero(
        "resources.max_decompressed_bytes",
        resources.max_decompressed_bytes,
    )?;
    require_nonzero("resources.max_features", resources.max_features)?;
    require_nonzero("resources.max_points", resources.max_points)?;
    require_nonzero("resources.max_storage_bytes", resources.max_storage_bytes)?;

    require_resource_limit("package.bytes", package.bytes, policy.max_package_bytes)?;
    require_resource_limit(
        "resources.max_package_bytes",
        resources.max_package_bytes,
        policy.max_package_bytes,
    )?;
    require_resource_limit(
        "resources.max_decompressed_bytes",
        resources.max_decompressed_bytes,
        policy.max_decompressed_bytes,
    )?;
    require_resource_limit(
        "resources.max_features",
        resources.max_features,
        policy.max_features,
    )?;
    require_resource_limit(
        "resources.max_points",
        resources.max_points,
        policy.max_points,
    )?;
    require_resource_limit(
        "resources.max_label_candidates",
        resources.max_label_candidates,
        policy.max_label_candidates,
    )?;
    require_resource_limit(
        "resources.max_storage_bytes",
        resources.max_storage_bytes,
        policy.max_storage_bytes,
    )?;
    if package.bytes > resources.max_package_bytes {
        return Err(ContextAdmissionError::InvalidField {
            field: "package.bytes",
            requirement: "must not exceed resources.max_package_bytes",
        });
    }
    if package.bytes > resources.max_decompressed_bytes {
        return Err(ContextAdmissionError::InvalidField {
            field: "package.bytes",
            requirement: "must not exceed resources.max_decompressed_bytes for compression `none`",
        });
    }
    if package.bytes > resources.max_storage_bytes {
        return Err(ContextAdmissionError::InvalidField {
            field: "package.bytes",
            requirement: "must not exceed resources.max_storage_bytes",
        });
    }
    if resources.max_points < resources.max_features {
        return Err(ContextAdmissionError::InvalidField {
            field: "resources.max_points",
            requirement: "must be at least resources.max_features",
        });
    }
    if resources.max_network_requests != 0 || resources.max_network_bytes != 0 {
        return Err(ContextAdmissionError::InvalidField {
            field: "resources.network",
            requirement: "must declare zero requests and zero bytes for bundled offline context",
        });
    }
    Ok(())
}

fn validate_build(
    build: &ContextBuildManifest,
    retrieved_at_utc: &str,
) -> Result<(), ContextAdmissionError> {
    validate_identifier(
        "build.generator_id",
        &build.generator_id,
        MAX_IDENTIFIER_BYTES,
    )?;
    validate_text(
        "build.generator_version",
        &build.generator_version,
        MAX_VERSION_BYTES,
        false,
    )?;
    validate_sha256("build.parameters_sha256", &build.parameters_sha256)?;
    let retrieved = parse_utc("source.retrieved_at_utc", retrieved_at_utc)?;
    let generated = parse_utc("build.generated_at_utc", &build.generated_at_utc)?;
    if generated < retrieved {
        return Err(ContextAdmissionError::InvalidField {
            field: "build.generated_at_utc",
            requirement: "must not precede source.retrieved_at_utc",
        });
    }
    Ok(())
}

pub(crate) fn validate_identifier(
    field: &'static str,
    value: &str,
    maximum: usize,
) -> Result<(), ContextAdmissionError> {
    let bytes = value.as_bytes();
    if bytes.is_empty()
        || bytes.len() > maximum
        || !bytes[0].is_ascii_lowercase() && !bytes[0].is_ascii_digit()
        || !bytes[bytes.len() - 1].is_ascii_lowercase() && !bytes[bytes.len() - 1].is_ascii_digit()
        || !bytes.iter().all(|byte| {
            byte.is_ascii_lowercase()
                || byte.is_ascii_digit()
                || matches!(*byte, b'-' | b'_' | b'.' | b'/')
        })
        || value.contains("//")
        || value.contains("/./")
        || value.contains("/../")
    {
        return Err(ContextAdmissionError::InvalidField {
            field,
            requirement: "must be a bounded lower-case stable identifier",
        });
    }
    Ok(())
}

pub(crate) fn validate_text(
    field: &'static str,
    value: &str,
    maximum: usize,
    allow_empty: bool,
) -> Result<(), ContextAdmissionError> {
    if value.len() > maximum
        || (!allow_empty && value.trim().is_empty())
        || value.trim() != value
        || value.chars().any(char::is_control)
    {
        return Err(ContextAdmissionError::InvalidField {
            field,
            requirement: "must be bounded non-control text without edge whitespace",
        });
    }
    Ok(())
}

pub(crate) fn validate_https_url(
    field: &'static str,
    value: &str,
) -> Result<(), ContextAdmissionError> {
    validate_text(field, value, MAX_URL_BYTES, false)?;
    let Some(remainder) = value.strip_prefix("https://") else {
        return Err(ContextAdmissionError::InvalidField {
            field,
            requirement: "must be a canonical HTTPS URL",
        });
    };
    let host = remainder.split('/').next().unwrap_or_default();
    if host.is_empty()
        || !host.contains('.')
        || value.contains('@')
        || value.contains('#')
        || value.contains('\\')
        || value.chars().any(char::is_whitespace)
    {
        return Err(ContextAdmissionError::InvalidField {
            field,
            requirement: "must be a canonical HTTPS URL without credentials or fragments",
        });
    }
    Ok(())
}

pub(crate) fn validate_sha256(
    field: &'static str,
    value: &str,
) -> Result<(), ContextAdmissionError> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(ContextAdmissionError::InvalidField {
            field,
            requirement: "must be exactly 64 lower-case hexadecimal SHA-256 characters",
        });
    }
    Ok(())
}

fn validate_relative_path(value: &str) -> Result<(), ContextAdmissionError> {
    validate_relative_path_field("package.location.relative_path", value)
}

pub(crate) fn validate_relative_path_field(
    field: &'static str,
    value: &str,
) -> Result<(), ContextAdmissionError> {
    if value.is_empty()
        || value.len() > MAX_PATH_BYTES
        || value.starts_with('/')
        || value.ends_with('/')
        || value.contains('\\')
        || value.contains(':')
        || value.chars().any(char::is_control)
    {
        return Err(ContextAdmissionError::InvalidField {
            field,
            requirement: "must be a bounded portable relative file path",
        });
    }
    for component in value.split('/') {
        if component.is_empty()
            || matches!(component, "." | "..")
            || !component
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        {
            return Err(ContextAdmissionError::InvalidField {
                field,
                requirement: "must contain only safe non-empty relative components",
            });
        }
    }
    Ok(())
}

fn validate_zoom_range(
    field: &'static str,
    minimum: u8,
    maximum: u8,
) -> Result<(), ContextAdmissionError> {
    if minimum > maximum || maximum > MAX_ZOOM {
        return Err(ContextAdmissionError::InvalidField {
            field,
            requirement: "must be ordered and lie within zoom levels 0 through 24",
        });
    }
    Ok(())
}

pub(crate) fn validate_bounded_text_collection(
    field: &'static str,
    values: &[String],
    maximum_count: usize,
    maximum_bytes: usize,
    require_nonempty: bool,
) -> Result<(), ContextAdmissionError> {
    if (require_nonempty && values.is_empty()) || values.len() > maximum_count {
        return Err(ContextAdmissionError::InvalidField {
            field,
            requirement: "has an invalid item count",
        });
    }
    let mut seen = BTreeSet::new();
    for value in values {
        validate_text(field, value, maximum_bytes, false)?;
        if !seen.insert(value.as_str()) {
            return Err(ContextAdmissionError::DuplicateValue {
                field,
                value: value.clone(),
            });
        }
    }
    Ok(())
}

pub(crate) fn parse_utc(
    field: &'static str,
    value: &str,
) -> Result<OffsetDateTime, ContextAdmissionError> {
    validate_text(field, value, MAX_VERSION_BYTES, false)?;
    let parsed = OffsetDateTime::parse(value, &Rfc3339).map_err(|_| {
        ContextAdmissionError::InvalidField {
            field,
            requirement: "must be an RFC 3339 UTC timestamp",
        }
    })?;
    if parsed.offset() != UtcOffset::UTC {
        return Err(ContextAdmissionError::InvalidField {
            field,
            requirement: "must use the UTC offset",
        });
    }
    Ok(parsed)
}

fn require_exact_value(
    field: &'static str,
    observed: &str,
    supported: &'static str,
) -> Result<(), ContextAdmissionError> {
    if observed == supported {
        Ok(())
    } else {
        Err(ContextAdmissionError::UnsupportedValue {
            field,
            observed: observed.to_owned(),
            supported: supported.to_owned(),
        })
    }
}

fn require_right_allowed(field: &'static str, observed: &str) -> Result<(), ContextAdmissionError> {
    if observed == RIGHTS_ALLOWED {
        Ok(())
    } else {
        Err(ContextAdmissionError::RightsNotAllowed {
            field,
            observed: observed.to_owned(),
        })
    }
}

fn require_nonzero(field: &'static str, value: u64) -> Result<(), ContextAdmissionError> {
    if value == 0 {
        Err(ContextAdmissionError::InvalidField {
            field,
            requirement: "must be at least 1",
        })
    } else {
        Ok(())
    }
}

fn require_resource_limit(
    resource: &'static str,
    declared: u64,
    maximum: u64,
) -> Result<(), ContextAdmissionError> {
    if declared > maximum {
        Err(ContextAdmissionError::ResourceLimit {
            resource,
            declared,
            maximum,
        })
    } else {
        Ok(())
    }
}

fn require_policy_limit(
    resource: &'static str,
    value: u64,
    hard_maximum: u64,
    allow_zero: bool,
) -> Result<(), ContextAdmissionError> {
    if (!allow_zero && value == 0) || value > hard_maximum {
        return Err(ContextAdmissionError::ResourceLimit {
            resource,
            declared: value,
            maximum: hard_maximum,
        });
    }
    Ok(())
}

pub(crate) fn usize_as_u64(value: usize) -> Result<u64, ContextAdmissionError> {
    u64::try_from(value).map_err(|_| ContextAdmissionError::InvalidField {
        field: "collection_length",
        requirement: "must fit an unsigned 64-bit count",
    })
}

pub(crate) fn sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use serde_json::{Value, json};

    use super::*;
    use crate::ContextAdmissionErrorCategory;

    fn hash(character: char) -> String {
        std::iter::repeat_n(character, 64).collect()
    }

    fn limits() -> ContextAdmissionLimits {
        ContextAdmissionLimits::new(
            16 * 1024,
            2 * 1024 * 1024,
            8 * 1024 * 1024,
            20_000,
            200_000,
            5_000,
            4 * 1024 * 1024,
        )
        .expect("test limits are bounded")
    }

    fn policy() -> ContextAdmissionPolicy {
        ContextAdmissionPolicy::new("fixture.context", 1, "fixture.muted", 1, limits())
            .expect("test policy is bounded")
    }

    fn manifest() -> ContextManifestV1 {
        ContextManifestV1 {
            schema_version: CONTEXT_MANIFEST_SCHEMA.to_owned(),
            manifest_id: "fixture.context.regional".to_owned(),
            source: ContextSourceManifest {
                id: "fixture.source".to_owned(),
                name: "Project-authored context fixture".to_owned(),
                data_version: "2026-08-22".to_owned(),
                snapshot_sha256: hash('a'),
                canonical_url: "https://example.invalid/context".to_owned(),
                retrieved_at_utc: "2026-08-22T12:00:00Z".to_owned(),
                rights: ContextRightsManifest {
                    license_expression: "LicenseRef-Project-Synthetic".to_owned(),
                    terms_url: "https://example.invalid/terms".to_owned(),
                    attribution: "Project-authored synthetic context.".to_owned(),
                    redistribution: "allowed".to_owned(),
                    cache: "allowed".to_owned(),
                    notice: "No external data.".to_owned(),
                },
                citations: vec!["fixture-context-v1".to_owned()],
            },
            style: ContextStyleManifest {
                id: "fixture.muted".to_owned(),
                version: 1,
                definition_sha256: hash('b'),
                layer_order: vec!["land".to_owned(), "places".to_owned()],
            },
            package: ContextPackageManifest {
                format_id: "fixture.context".to_owned(),
                format_version: 1,
                location: ContextPackageLocation {
                    kind: "bundled_file".to_owned(),
                    relative_path: "context/fixture-v1.eewctx".to_owned(),
                },
                sha256: hash('c'),
                bytes: 4_096,
                compression: "none".to_owned(),
            },
            spatial: ContextSpatialManifest {
                crs: "EPSG:4326".to_owned(),
                axis_order: "longitude_latitude".to_owned(),
                datum: "WGS84".to_owned(),
                bounds: ContextBounds {
                    west_longitude_deg: -120.0,
                    south_latitude_deg: 33.0,
                    east_longitude_deg: -115.0,
                    north_latitude_deg: 38.0,
                },
                antimeridian: "no_wrap".to_owned(),
                tile_matrix: "none".to_owned(),
                min_zoom: 0,
                max_zoom: 10,
            },
            layers: vec![
                ContextLayerManifest {
                    id: "land".to_owned(),
                    kind: "land".to_owned(),
                    min_zoom: 0,
                    max_zoom: 10,
                    attributes: vec!["source_id".to_owned()],
                },
                ContextLayerManifest {
                    id: "places".to_owned(),
                    kind: "place".to_owned(),
                    min_zoom: 3,
                    max_zoom: 10,
                    attributes: vec!["name".to_owned(), "rank".to_owned()],
                },
            ],
            resources: ContextResourceManifest {
                max_package_bytes: 8_192,
                max_decompressed_bytes: 65_536,
                max_features: 1_000,
                max_points: 10_000,
                max_label_candidates: 200,
                max_storage_bytes: 16_384,
                max_network_requests: 0,
                max_network_bytes: 0,
            },
            build: ContextBuildManifest {
                generator_id: "eew.context.fixture-builder".to_owned(),
                generator_version: "fixture-1".to_owned(),
                generated_at_utc: "2026-08-22T12:00:01Z".to_owned(),
                parameters_sha256: hash('d'),
            },
            known_limitations: vec!["Synthetic geometry; not geographic evidence.".to_owned()],
        }
    }

    fn bytes(value: &ContextManifestV1) -> Vec<u8> {
        serde_json::to_vec(value).expect("test manifest serializes")
    }

    fn value() -> Value {
        serde_json::to_value(manifest()).expect("test manifest converts to JSON")
    }

    #[test]
    fn a_complete_bundled_manifest_is_admitted_with_an_exact_receipt() {
        let manifest = manifest();
        let bytes = bytes(&manifest);
        let admitted = admit_context_manifest(&bytes, &policy()).expect("valid manifest");
        assert_eq!(admitted.manifest(), &manifest);
        assert_eq!(admitted.receipt().schema_version, ADMISSION_RECEIPT_SCHEMA);
        assert_eq!(admitted.receipt().manifest_id, manifest.manifest_id);
        assert_eq!(admitted.receipt().manifest_sha256, sha256(&bytes));
        assert_eq!(admitted.receipt().source_snapshot_sha256, hash('a'));
        assert_eq!(admitted.receipt().package_sha256, hash('c'));
        assert_eq!(admitted.receipt().layer_count, 2);
        assert!(!admitted.receipt().network_access);
    }

    #[test]
    fn the_receipt_hash_identifies_exact_manifest_bytes_not_only_semantics() {
        let compact = bytes(&manifest());
        let pretty = serde_json::to_vec_pretty(&manifest()).expect("pretty manifest serializes");
        let compact_admitted = admit_context_manifest(&compact, &policy()).expect("compact valid");
        let pretty_admitted = admit_context_manifest(&pretty, &policy()).expect("pretty valid");
        assert_eq!(compact_admitted.manifest(), pretty_admitted.manifest());
        assert_ne!(
            compact_admitted.receipt().manifest_sha256,
            pretty_admitted.receipt().manifest_sha256
        );
    }

    #[test]
    fn package_bytes_require_exact_size_and_hash_before_decoder_access() {
        let package = b"project-authored synthetic context package";
        let package_bytes = u64::try_from(package.len()).expect("fixture length fits u64");
        let mut candidate = manifest();
        candidate.package.bytes = package_bytes;
        candidate.package.sha256 = sha256(package);
        candidate.resources.max_package_bytes = package_bytes;
        candidate.resources.max_decompressed_bytes = package_bytes;
        candidate.resources.max_storage_bytes = package_bytes;

        let manifest_bytes = bytes(&candidate);
        let admitted =
            admit_context_manifest(&manifest_bytes, &policy()).expect("fixture manifest is valid");
        let verified = verify_context_package_bytes(&admitted, package)
            .expect("matching immutable package bytes are verified");
        assert_eq!(verified.admitted_manifest(), &admitted);
        assert_eq!(verified.bytes(), package);

        let short = &package[..package.len() - 1];
        let error = verify_context_package_bytes(&admitted, short)
            .expect_err("truncated bytes must fail before hashing or decoding");
        assert!(matches!(
            error,
            ContextAdmissionError::PackageSizeMismatch {
                expected,
                observed
            } if expected == package_bytes && observed == package_bytes - 1
        ));
        assert_eq!(error.category(), ContextAdmissionErrorCategory::Integrity);

        let mut corrupt = package.to_vec();
        corrupt[0] ^= 1;
        let error = verify_context_package_bytes(&admitted, &corrupt)
            .expect_err("same-size bytes with another digest must fail");
        assert!(matches!(
            error,
            ContextAdmissionError::PackageHashMismatch { .. }
        ));
        assert_eq!(error.category(), ContextAdmissionErrorCategory::Integrity);
    }

    #[test]
    fn style_bytes_require_the_exact_hash_and_hard_size_bound() {
        let style = b"project-authored semantic style";
        let mut candidate = manifest();
        candidate.style.definition_sha256 = sha256(style);
        let manifest_bytes = bytes(&candidate);
        let admitted = admit_context_manifest(&manifest_bytes, &policy()).expect("manifest");
        let verified = verify_context_style_bytes(&admitted, style).expect("exact style");
        assert_eq!(verified.admitted_manifest(), &admitted);
        assert_eq!(verified.bytes(), style);

        let mut substituted = style.to_vec();
        substituted[0] ^= 1;
        assert!(matches!(
            verify_context_style_bytes(&admitted, &substituted),
            Err(ContextAdmissionError::StyleHashMismatch { .. })
        ));
        assert!(matches!(
            verify_context_style_bytes(&admitted, &[0; HARD_MAX_CONTEXT_STYLE_BYTES + 1]),
            Err(ContextAdmissionError::StyleTooLarge { .. })
        ));
    }

    #[test]
    fn the_manifest_byte_ceiling_is_checked_before_json() {
        let tight = ContextAdmissionLimits::new(8, 10, 10, 1, 1, 0, 10)
            .expect("tight policy remains under hard maxima");
        let policy = ContextAdmissionPolicy::new("fixture.context", 1, "fixture.muted", 1, tight)
            .expect("policy");
        let error = admit_context_manifest(&[b'!'; 9], &policy).expect_err("over limit");
        assert!(matches!(
            error,
            ContextAdmissionError::ManifestTooLarge {
                actual: 9,
                maximum: 8
            }
        ));
        assert_eq!(error.category(), ContextAdmissionErrorCategory::Parse);
    }

    #[test]
    fn schema_and_unknown_fields_fail_closed() {
        let mut unsupported = manifest();
        unsupported.schema_version = "eew.map-context.manifest/2".to_owned();
        let error = admit_context_manifest(&bytes(&unsupported), &policy())
            .expect_err("future schema must not fall through");
        assert!(matches!(
            error,
            ContextAdmissionError::UnsupportedSchema { .. }
        ));

        let mut unknown = value();
        unknown["unexpected"] = json!(true);
        let error = admit_context_manifest(&serde_json::to_vec(&unknown).expect("JSON"), &policy())
            .expect_err("unknown fields must fail");
        assert!(matches!(error, ContextAdmissionError::Json { .. }));

        let duplicate_schema = format!(
            "{{\"schema_version\":\"{CONTEXT_MANIFEST_SCHEMA}\",\"schema_version\":\"{CONTEXT_MANIFEST_SCHEMA}\"}}"
        );
        assert!(matches!(
            admit_context_manifest(duplicate_schema.as_bytes(), &policy()),
            Err(ContextAdmissionError::Json { .. })
        ));
    }

    #[test]
    fn policy_limits_cannot_exceed_hard_bounds_or_be_zero_when_work_is_required() {
        assert!(ContextAdmissionLimits::new(0, 1, 1, 1, 1, 0, 1).is_err());
        assert!(
            ContextAdmissionLimits::new(HARD_MAX_CONTEXT_MANIFEST_BYTES + 1, 1, 1, 1, 1, 0, 1)
                .is_err()
        );
        assert!(
            ContextAdmissionLimits::new(1, HARD_MAX_CONTEXT_PACKAGE_BYTES + 1, 1, 1, 1, 0, 1)
                .is_err()
        );
        assert!(ContextAdmissionLimits::new(1, 1, 1, 0, 1, 0, 1).is_err());
        assert!(ContextAdmissionLimits::new(1, 2, 1, 1, 1, 0, 2).is_err());
        assert!(ContextAdmissionLimits::new(1, 2, 2, 1, 1, 0, 1).is_err());
        assert!(ContextAdmissionLimits::new(1, 1, 1, 2, 1, 0, 1).is_err());
        assert!(ContextAdmissionPolicy::new("Bad ID", 1, "style", 1, limits()).is_err());
        assert!(ContextAdmissionPolicy::new("format", 0, "style", 1, limits()).is_err());
    }

    #[test]
    fn format_and_style_are_explicit_policy_allowlists() {
        let mut wrong_format = manifest();
        wrong_format.package.format_id = "another.format".to_owned();
        let error = admit_context_manifest(&bytes(&wrong_format), &policy())
            .expect_err("unknown decoder cannot enter");
        assert!(matches!(
            error,
            ContextAdmissionError::UnsupportedValue {
                field: "package.format",
                ..
            }
        ));

        let mut wrong_style = manifest();
        wrong_style.style.version = 2;
        let error = admit_context_manifest(&bytes(&wrong_style), &policy())
            .expect_err("unknown style cannot enter");
        assert!(matches!(
            error,
            ContextAdmissionError::UnsupportedValue { field: "style", .. }
        ));
    }

    #[test]
    fn redistribution_cache_and_known_license_are_required() {
        for (field, disposition) in [
            ("redistribution", "unknown"),
            ("redistribution", "conditional"),
            ("redistribution", "prohibited"),
            ("cache", "unknown"),
            ("cache", "conditional"),
            ("cache", "prohibited"),
        ] {
            let mut candidate = manifest();
            if field == "redistribution" {
                candidate.source.rights.redistribution = disposition.to_owned();
            } else {
                candidate.source.rights.cache = disposition.to_owned();
            }
            let error = admit_context_manifest(&bytes(&candidate), &policy())
                .expect_err("unresolved rights cannot enter a bundle");
            assert_eq!(error.category(), ContextAdmissionErrorCategory::Rights);
        }

        let mut unknown_license = manifest();
        unknown_license.source.rights.license_expression = "UNKNOWN".to_owned();
        assert!(matches!(
            admit_context_manifest(&bytes(&unknown_license), &policy()),
            Err(ContextAdmissionError::RightsNotAllowed { .. })
        ));
    }

    #[test]
    fn package_paths_are_portable_relative_and_non_traversing() {
        for path in [
            "../context.eewctx",
            "context/../context.eewctx",
            "/context/context.eewctx",
            "C:/context/context.eewctx",
            "context\\context.eewctx",
            "context//context.eewctx",
            "context/",
        ] {
            let mut candidate = manifest();
            candidate.package.location.relative_path = path.to_owned();
            assert!(matches!(
                admit_context_manifest(&bytes(&candidate), &policy()),
                Err(ContextAdmissionError::InvalidField {
                    field: "package.location.relative_path",
                    ..
                })
            ));
        }
    }

    #[test]
    fn hashes_must_be_exact_lower_case_sha256() {
        for invalid in [hash('A'), "0".repeat(63), "g".repeat(64)] {
            let mut candidate = manifest();
            candidate.package.sha256 = invalid;
            assert!(admit_context_manifest(&bytes(&candidate), &policy()).is_err());
        }
    }

    #[test]
    fn crs_axis_datum_antimeridian_tile_matrix_access_and_compression_are_typed() {
        let mutations: [fn(&mut ContextManifestV1); 7] = [
            |value| value.spatial.crs = "EPSG:3857".to_owned(),
            |value| value.spatial.axis_order = "latitude_longitude".to_owned(),
            |value| value.spatial.datum = "unknown".to_owned(),
            |value| value.spatial.antimeridian = "wrap".to_owned(),
            |value| value.spatial.tile_matrix = "web_mercator_quad".to_owned(),
            |value| value.package.location.kind = "remote_endpoint".to_owned(),
            |value| value.package.compression = "zstd".to_owned(),
        ];
        for mutate in mutations {
            let mut candidate = manifest();
            mutate(&mut candidate);
            let error = admit_context_manifest(&bytes(&candidate), &policy())
                .expect_err("unsupported profile must fail");
            assert_eq!(
                error.category(),
                ContextAdmissionErrorCategory::UnsupportedProfile
            );
        }
    }

    #[test]
    fn bounds_and_zoom_ranges_reject_inversion_wrapping_and_out_of_domain_values() {
        let mutations: [fn(&mut ContextManifestV1); 6] = [
            |value| value.spatial.bounds.east_longitude_deg = -121.0,
            |value| value.spatial.bounds.west_longitude_deg = -181.0,
            |value| value.spatial.bounds.north_latitude_deg = 91.0,
            |value| value.spatial.bounds.south_latitude_deg = 40.0,
            |value| value.spatial.max_zoom = 25,
            |value| value.layers[0].max_zoom = 11,
        ];
        for mutate in mutations {
            let mut candidate = manifest();
            mutate(&mut candidate);
            assert!(admit_context_manifest(&bytes(&candidate), &policy()).is_err());
        }
    }

    #[test]
    fn layer_and_style_identities_are_unique_complete_and_bounded() {
        let mut uppercase_source_attribute = manifest();
        uppercase_source_attribute.layers[0].attributes = vec!["FEATURECLA".to_owned()];
        assert!(admit_context_manifest(&bytes(&uppercase_source_attribute), &policy()).is_ok());

        let mut invalid_source_attribute = manifest();
        invalid_source_attribute.layers[0].attributes = vec!["not-portable".to_owned()];
        assert!(admit_context_manifest(&bytes(&invalid_source_attribute), &policy()).is_err());

        let mut duplicate_layer = manifest();
        duplicate_layer.layers[1].id = "land".to_owned();
        assert!(matches!(
            admit_context_manifest(&bytes(&duplicate_layer), &policy()),
            Err(ContextAdmissionError::DuplicateValue {
                field: "layers[].id",
                ..
            })
        ));

        let mut duplicate_order = manifest();
        duplicate_order.style.layer_order[1] = "land".to_owned();
        assert!(matches!(
            admit_context_manifest(&bytes(&duplicate_order), &policy()),
            Err(ContextAdmissionError::DuplicateValue {
                field: "style.layer_order",
                ..
            })
        ));

        let mut missing = manifest();
        missing.style.layer_order[1] = "coast".to_owned();
        assert!(matches!(
            admit_context_manifest(&bytes(&missing), &policy()),
            Err(ContextAdmissionError::MissingReference { .. })
        ));

        let mut duplicate_attribute = manifest();
        duplicate_attribute.layers[1].attributes[1] = "name".to_owned();
        assert!(matches!(
            admit_context_manifest(&bytes(&duplicate_attribute), &policy()),
            Err(ContextAdmissionError::DuplicateValue {
                field: "layers[].attributes",
                ..
            })
        ));

        let mut too_many = manifest();
        too_many.layers = (0..=MAX_CONTEXT_LAYERS)
            .map(|index| ContextLayerManifest {
                id: format!("layer-{index}"),
                kind: "land".to_owned(),
                min_zoom: 0,
                max_zoom: 10,
                attributes: Vec::new(),
            })
            .collect();
        assert!(admit_context_manifest(&bytes(&too_many), &policy()).is_err());

        let mut too_many_attributes = manifest();
        too_many_attributes.layers[0].attributes = (0..=MAX_CONTEXT_ATTRIBUTES_PER_LAYER)
            .map(|index| format!("attribute-{index}"))
            .collect();
        assert!(matches!(
            admit_context_manifest(&bytes(&too_many_attributes), &policy()),
            Err(ContextAdmissionError::ResourceLimit {
                resource: "attributes_per_layer",
                ..
            })
        ));

        let mut unsupported_kind = manifest();
        unsupported_kind.layers[0].kind = "road".to_owned();
        assert!(matches!(
            admit_context_manifest(&bytes(&unsupported_kind), &policy()),
            Err(ContextAdmissionError::UnsupportedValue {
                field: "layers[].kind",
                ..
            })
        ));
    }

    #[test]
    fn every_declared_resource_is_checked_against_the_caller_policy() {
        let mutations: [fn(&mut ContextManifestV1); 7] = [
            |value| value.package.bytes = limits().max_package_bytes() + 1,
            |value| value.resources.max_package_bytes = limits().max_package_bytes() + 1,
            |value| {
                value.resources.max_decompressed_bytes = limits().max_decompressed_bytes() + 1;
            },
            |value| value.resources.max_features = limits().max_features() + 1,
            |value| value.resources.max_points = limits().max_points() + 1,
            |value| {
                value.resources.max_label_candidates = limits().max_label_candidates() + 1;
            },
            |value| value.resources.max_storage_bytes = limits().max_storage_bytes() + 1,
        ];
        for mutate in mutations {
            let mut candidate = manifest();
            mutate(&mut candidate);
            let error = admit_context_manifest(&bytes(&candidate), &policy())
                .expect_err("caller ceiling must hold");
            assert_eq!(
                error.category(),
                ContextAdmissionErrorCategory::ResourceLimit
            );
        }
    }

    #[test]
    fn package_cross_limits_and_network_budget_fail_closed() {
        let mutations: [fn(&mut ContextManifestV1); 5] = [
            |value| value.resources.max_package_bytes = value.package.bytes - 1,
            |value| value.resources.max_decompressed_bytes = value.package.bytes - 1,
            |value| value.resources.max_storage_bytes = value.package.bytes - 1,
            |value| value.resources.max_points = value.resources.max_features - 1,
            |value| value.resources.max_network_requests = 1,
        ];
        for mutate in mutations {
            let mut candidate = manifest();
            mutate(&mut candidate);
            assert!(admit_context_manifest(&bytes(&candidate), &policy()).is_err());
        }
        let mut network_bytes = manifest();
        network_bytes.resources.max_network_bytes = 1;
        assert!(admit_context_manifest(&bytes(&network_bytes), &policy()).is_err());
    }

    #[test]
    fn provenance_timestamps_are_utc_ordered_and_urls_are_non_credentialed_https() {
        let mutations: [fn(&mut ContextManifestV1); 5] = [
            |value| value.source.retrieved_at_utc = "2026-08-22T12:00:00-04:00".to_owned(),
            |value| value.build.generated_at_utc = "2026-08-22T11:59:59Z".to_owned(),
            |value| value.source.canonical_url = "http://example.invalid/context".to_owned(),
            |value| value.source.canonical_url = "https://user@example.invalid/context".to_owned(),
            |value| value.source.rights.terms_url = "https://example.invalid/terms#old".to_owned(),
        ];
        for mutate in mutations {
            let mut candidate = manifest();
            mutate(&mut candidate);
            assert!(admit_context_manifest(&bytes(&candidate), &policy()).is_err());
        }
    }

    #[test]
    fn citations_limitations_and_identifiers_cannot_be_empty_duplicate_or_unbounded() {
        let mut no_citation = manifest();
        no_citation.source.citations.clear();
        assert!(admit_context_manifest(&bytes(&no_citation), &policy()).is_err());

        let mut duplicate_citation = manifest();
        duplicate_citation
            .source
            .citations
            .push("fixture-context-v1".to_owned());
        assert!(matches!(
            admit_context_manifest(&bytes(&duplicate_citation), &policy()),
            Err(ContextAdmissionError::DuplicateValue { .. })
        ));

        let mut bad_id = manifest();
        bad_id.manifest_id = "Not Stable".to_owned();
        assert!(admit_context_manifest(&bytes(&bad_id), &policy()).is_err());

        let mut control = manifest();
        control.source.name = "bad\nname".to_owned();
        assert!(admit_context_manifest(&bytes(&control), &policy()).is_err());

        let mut too_many_citations = manifest();
        too_many_citations.source.citations = (0..=MAX_CONTEXT_CITATIONS)
            .map(|index| format!("citation {index}"))
            .collect();
        assert!(admit_context_manifest(&bytes(&too_many_citations), &policy()).is_err());

        let mut too_many_limitations = manifest();
        too_many_limitations.known_limitations = (0..=MAX_CONTEXT_KNOWN_LIMITATIONS)
            .map(|index| format!("limitation {index}"))
            .collect();
        assert!(admit_context_manifest(&bytes(&too_many_limitations), &policy()).is_err());
    }

    #[test]
    fn the_manifest_reader_contains_no_file_or_network_io_surface() {
        let source = include_str!("manifest.rs");
        let production = source
            .split("#[cfg(test)]")
            .next()
            .expect("the test module follows production code");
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
        fn arbitrary_bounded_bytes_never_escape_as_a_panic(
            data in prop::collection::vec(any::<u8>(), 0..(HARD_MAX_CONTEXT_MANIFEST_BYTES + 128))
        ) {
            let _result = admit_context_manifest(&data, &policy());
        }
    }
}
