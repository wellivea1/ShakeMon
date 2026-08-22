//! Versioned, fail-closed admission for cartographic context manifests.
//!
//! This crate owns no scientific product and performs no file or network I/O.
//! It validates an untrusted manifest before a later loader may resolve the
//! declared local package. Its separate byte verifier checks exact size and
//! hash before a future decoder sees trusted bytes; no format is decoded here.

#![forbid(unsafe_code)]

mod error;
mod manifest;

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
