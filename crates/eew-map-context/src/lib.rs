//! Versioned, fail-closed admission for cartographic context manifests.
//!
//! This crate owns no scientific product and performs no file or network I/O.
//! It validates an untrusted manifest before a later loader may resolve the
//! declared local package. Its separate byte verifier checks exact size and
//! hash before a future decoder sees trusted bytes. A separate source-inventory
//! contract pins upstream release, rights, exact inputs, retained attributes,
//! and deterministic build parameters, then verifies a framed source snapshot
//! from caller-provided bytes. No geographic format is decoded here.

#![forbid(unsafe_code)]

mod error;
mod manifest;
mod source;

pub use error::{ContextAdmissionError, ContextAdmissionErrorCategory};
pub use manifest::{
    ADMISSION_RECEIPT_SCHEMA, AdmittedContextManifest, CONTEXT_MANIFEST_SCHEMA,
    ContextAdmissionLimits, ContextAdmissionPolicy, ContextAdmissionReceipt, ContextBounds,
    ContextBuildManifest, ContextLayerManifest, ContextManifestV1, ContextPackageLocation,
    ContextPackageManifest, ContextResourceManifest, ContextRightsManifest, ContextSourceManifest,
    ContextSpatialManifest, ContextStyleManifest, HARD_MAX_CONTEXT_DECOMPRESSED_BYTES,
    HARD_MAX_CONTEXT_FEATURES, HARD_MAX_CONTEXT_LABEL_CANDIDATES, HARD_MAX_CONTEXT_MANIFEST_BYTES,
    HARD_MAX_CONTEXT_PACKAGE_BYTES, HARD_MAX_CONTEXT_POINTS, HARD_MAX_CONTEXT_STORAGE_BYTES,
    MAX_CONTEXT_ATTRIBUTES_PER_LAYER, MAX_CONTEXT_CITATIONS, MAX_CONTEXT_KNOWN_LIMITATIONS,
    MAX_CONTEXT_LAYERS, VerifiedContextPackage, admit_context_manifest,
    verify_context_package_bytes,
};
pub use source::{
    AdmittedContextSourceInventory, CONTEXT_SOURCE_INVENTORY_SCHEMA, ContextSourceAdmissionPolicy,
    ContextSourceArtifact, ContextSourceArtifactInput, ContextSourceBuildIdentity,
    ContextSourceBuildPlan, ContextSourceIdentity, ContextSourceInventoryReceipt,
    ContextSourceInventoryV1, ContextSourceLimits, ContextSourceRelease,
    ContextSourceVerificationReceipt, HARD_MAX_SOURCE_ARTIFACT_BYTES, HARD_MAX_SOURCE_ARTIFACTS,
    HARD_MAX_SOURCE_INVENTORY_BYTES, HARD_MAX_SOURCE_TOTAL_BYTES, SOURCE_INVENTORY_RECEIPT_SCHEMA,
    SOURCE_SNAPSHOT_SCHEMA, SOURCE_VERIFICATION_RECEIPT_SCHEMA, VerifiedContextSourceArtifact,
    VerifiedContextSourceSnapshot, admit_context_source_inventory, verify_context_source_artifacts,
};
