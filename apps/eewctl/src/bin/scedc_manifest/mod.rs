//! Strict, deterministic SCEDC corpus planning and bounded listing observation.

mod acquire;
mod availability;
mod catalog;
mod fetch;
mod inventory;
mod metadata;
mod model;
mod planner;
mod private_storage;
mod resume;
mod storage;

#[cfg(test)]
mod availability_tests;
#[cfg(test)]
mod resume_tests;
#[cfg(test)]
mod tests;

use std::path::Path;

use anyhow::{Context, Result, ensure};

use acquire::acquire_from_manifest as acquire_from_manifest_unchecked;
use availability::{MAX_LISTING_RESPONSE_BYTES, build_snapshot_report, plan_listings};
use model::{Manifest, PlanRequest, VerificationOutput};
use planner::build_manifest;
use storage::read_bounded;

pub(crate) use catalog::intersect_catalog;
pub(crate) use fetch::fetch_listings_to_directory;
pub(crate) use inventory::inventory_object;
pub(crate) use metadata::admit_metadata;
pub(crate) use model::ObjectKind as ObjectKindArg;
pub(crate) use storage::write_create_new;

pub(crate) const REQUEST_SCHEMA: &str = "eew.scedc-corpus-plan.request/1";
pub(crate) const MANIFEST_SCHEMA: &str = "eew.scedc-corpus-plan.manifest/1";
pub(crate) const LISTING_SCHEMA: &str = "eew.scedc-corpus-plan.listings/1";
pub(crate) const SNAPSHOT_SCHEMA: &str = "eew.scedc-corpus-plan.snapshot/1";
pub(crate) const FETCH_REPORT_SCHEMA: &str = "eew.scedc-corpus-plan.fetch-report/1";
pub(crate) const INVENTORY_SCHEMA: &str = "eew.scedc-corpus-plan.object-inventory/1";
pub(crate) const CATALOG_SCHEMA: &str = "eew.scedc-corpus-plan.catalog-intersection/1";
pub(crate) const METADATA_SCHEMA: &str = "eew.scedc-corpus-plan.metadata-admission/1";
pub(crate) const ACQUISITION_RECEIPT_SCHEMA: &str = "eew.scedc-corpus-plan.acquisition-receipt/1";
const VERIFY_SCHEMA: &str = "eew.scedc-corpus-plan.verify/1";
pub(crate) const MAX_REQUEST_BYTES: u64 = 1_048_576;
const MAX_MANIFEST_BYTES: u64 = 16 * 1_048_576;
pub(crate) const SCEDC_BUCKET: &str = "scedc-pds";
pub(crate) const SCEDC_REGION: &str = "us-west-2";
pub(crate) const SCEDC_TERMS_ID: &str = "scedc-aws-direct-grant/2026-08-16";
pub(crate) const SCEDC_DATASET_DOI: &str = "10.7909/C3WD3xH1";
pub(crate) const CI_NETWORK_DOI: &str = "10.7914/SN/CI";
pub(crate) const EVIDENCE_POPULATION: &str = "southern_california_primary";
pub(crate) const STORAGE_NAMESPACE: &str = "scedc-ci";
pub(crate) const GIB: u64 = 1_073_741_824;

/// Acquires source-dependent payloads only after canonical proof that the
/// destination is outside every Git worktree. Keeping the guard at this module
/// boundary prevents a non-CLI caller from bypassing the policy.
pub(crate) fn acquire_from_manifest(
    manifest_path: &Path,
    object_directory: &Path,
    maximum_objects: Option<usize>,
    only_kind: Option<model::ObjectKind>,
    prior_receipt: Option<&Path>,
) -> Result<Vec<u8>> {
    let canonical = private_storage::validate_private_payload_directory(object_directory)?;
    acquire_from_manifest_unchecked(
        manifest_path,
        &canonical,
        maximum_objects,
        only_kind,
        prior_receipt,
    )
}

pub(crate) fn plan_from_path(path: &Path) -> Result<Vec<u8>> {
    let bytes = read_bounded(path, MAX_REQUEST_BYTES, "plan request")?;
    let request = serde_json::from_slice::<PlanRequest>(&bytes)
        .with_context(|| format!("parse strict plan request {}", path.display()))?;
    serialize_pretty(&build_manifest(request)?)
}

/// Emit the exact bounded set of S3 listing requests a plan implies.
///
/// This is the mechanical review ADR-0031 §4 asks for: it states precisely what
/// will be asked of the archive, and how much of the stage's remote-operation
/// budget that consumes, before anything is asked.
pub(crate) fn listings_from_path(path: &Path) -> Result<Vec<u8>> {
    let bytes = read_bounded(path, MAX_REQUEST_BYTES, "plan request")?;
    let request = serde_json::from_slice::<PlanRequest>(&bytes)
        .with_context(|| format!("parse strict plan request {}", path.display()))?;
    serialize_pretty(&plan_listings(&request)?)
}

/// Reconcile captured S3 listing responses against a plan.
///
/// Returns the accounting report and, separately, the plan request that now
/// carries the observed snapshot and is ready for `plan`.
pub(crate) fn snapshot_from_paths(
    request_path: &Path,
    listing_paths: &[std::path::PathBuf],
    observed_at_utc: &str,
) -> Result<(Vec<u8>, Vec<u8>)> {
    ensure!(
        !listing_paths.is_empty(),
        "at least one --listing path is required"
    );
    let bytes = read_bounded(request_path, MAX_REQUEST_BYTES, "plan request")?;
    let request = serde_json::from_slice::<PlanRequest>(&bytes)
        .with_context(|| format!("parse strict plan request {}", request_path.display()))?;

    let maximum = u64::try_from(MAX_LISTING_RESPONSE_BYTES)
        .context("listing response bound does not fit u64")?;
    let pages = listing_paths
        .iter()
        .map(|path| read_bounded(path, maximum, "listing response"))
        .collect::<Result<Vec<_>>>()?;

    let report = build_snapshot_report(&request, &pages, observed_at_utc)?;
    let resolved = serialize_pretty(&report.request)?;
    Ok((serialize_pretty(&report)?, resolved))
}

pub(crate) fn verify_from_path(path: &Path) -> Result<Vec<u8>> {
    let bytes = read_bounded(path, MAX_MANIFEST_BYTES, "manifest")?;
    let observed = serde_json::from_slice::<Manifest>(&bytes)
        .with_context(|| format!("parse manifest {}", path.display()))?;
    let expected = build_manifest(observed.request.clone())?;
    ensure!(
        observed == expected,
        "manifest differs from its deterministic rebuild"
    );
    serialize_pretty(&VerificationOutput {
        schema_version: VERIFY_SCHEMA,
        status: "ok",
        plan_id: observed.plan_id.clone(),
        object_count: observed.projection.total_object_count,
        unresolved_object_count: observed.projection.unresolved_object_count,
        transfer_ready: observed.projection.transfer_ready,
        network_access_performed: observed.network_access_performed,
        warning_capability: false,
        qualification: "manifest identity and budget verification only; no data access or scientific qualification",
    })
}

pub(crate) fn serialize_pretty<T: serde::Serialize>(value: &T) -> Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec_pretty(value)?;
    bytes.push(b'\n');
    Ok(bytes)
}
