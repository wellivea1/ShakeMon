//! Strict, deterministic SCEDC corpus planning without network access.

mod model;
mod planner;
mod storage;

#[cfg(test)]
mod tests;

use std::path::Path;

use anyhow::{Context, Result, ensure};

use model::{Manifest, PlanRequest, VerificationOutput};
use planner::build_manifest;
use storage::read_bounded;

pub(crate) use storage::write_create_new;

pub(crate) const REQUEST_SCHEMA: &str = "eew.scedc-corpus-plan.request/1";
pub(crate) const MANIFEST_SCHEMA: &str = "eew.scedc-corpus-plan.manifest/1";
const VERIFY_SCHEMA: &str = "eew.scedc-corpus-plan.verify/1";
const MAX_REQUEST_BYTES: u64 = 1_048_576;
const MAX_MANIFEST_BYTES: u64 = 16 * 1_048_576;
pub(crate) const SCEDC_BUCKET: &str = "scedc-pds";
pub(crate) const SCEDC_REGION: &str = "us-west-2";
pub(crate) const SCEDC_TERMS_ID: &str = "scedc-aws-direct-grant/2026-08-16";
pub(crate) const SCEDC_DATASET_DOI: &str = "10.7909/C3WD3xH1";
pub(crate) const CI_NETWORK_DOI: &str = "10.7914/SN/CI";
pub(crate) const EVIDENCE_POPULATION: &str = "southern_california_primary";
pub(crate) const STORAGE_NAMESPACE: &str = "scedc-ci";
pub(crate) const GIB: u64 = 1_073_741_824;

pub(crate) fn plan_from_path(path: &Path) -> Result<Vec<u8>> {
    let bytes = read_bounded(path, MAX_REQUEST_BYTES, "plan request")?;
    let request = serde_json::from_slice::<PlanRequest>(&bytes)
        .with_context(|| format!("parse strict plan request {}", path.display()))?;
    serialize_pretty(&build_manifest(request)?)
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
        network_access_performed: false,
        warning_capability: false,
        qualification: "manifest identity and budget verification only; no data access or scientific qualification",
    })
}

fn serialize_pretty<T: serde::Serialize>(value: &T) -> Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec_pretty(value)?;
    bytes.push(b'\n');
    Ok(bytes)
}
