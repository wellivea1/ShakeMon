//! Deciding whether a payload already on disk may be reused.
//!
//! The previous rule was that a file of the expected size could be re-hashed
//! and marked already present. That establishes the file is internally
//! consistent with itself. It establishes nothing about whether the file is the
//! object the manifest authorized: any content of the right length passed, and
//! the hash it computed was recorded as though it were evidence when nothing
//! had ever compared it to anything.
//!
//! Reuse now requires a **prior acquisition receipt** that binds, together:
//! the receipt schema and the tool that wrote it, the manifest SHA-256, the
//! exact object key, the expected size, the stored relative path, the payload
//! SHA-256, the source terms, the evidence population, the private storage
//! namespace, and a status meaning the object was completely promoted. The
//! local file is then re-hashed and must equal the receipt's hash exactly.
//!
//! Anything else fails closed. In particular a present file with no receipt
//! binding it is neither reused nor overwritten: it may be an earlier revision
//! something already depends on, and this program has no basis to decide.

use std::{
    collections::BTreeMap,
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use eew_ingest::sha256_lower_hex;
use serde::{Deserialize, Serialize};

use super::{ACQUISITION_RECEIPT_SCHEMA, model::PlannedObject, storage::read_bounded};

/// Upper bound on a prior receipt, generous for a corpus-sized object list.
const MAX_RECEIPT_BYTES: u64 = 16 * 1_048_576;

/// Buffer used when re-hashing a local payload.
const READ_VERIFY_BUFFER_BYTES: usize = 65_536;

/// A prior receipt's per-object record, as read back.
///
/// Deliberately a separate type from the record this run writes. Reading a
/// receipt back through the writer's own struct would make every future field
/// addition a silent compatibility question; here the fields that must bind are
/// exactly the fields named.
#[derive(Clone, Debug, Deserialize)]
struct PriorObject {
    key: String,
    status: String,
    expected_size_bytes: u64,
    content_sha256: Option<String>,
    storage_relative_path: String,
    source_terms_id: String,
    evidence_population: String,
    storage_namespace: String,
}

#[derive(Clone, Debug, Deserialize)]
struct PriorReceipt {
    schema_version: String,
    manifest_sha256: String,
    acquisition_tool: String,
    objects: Vec<PriorObject>,
}

/// Statuses that mean the payload was completely promoted.
///
/// `Skipped` and `Failed` promoted nothing, so a record carrying either is not
/// evidence that a file on disk is anything.
const PROMOTED_STATUSES: [&str; 2] = ["retrieved", "already_present"];

/// What a verified reuse rests on, recorded in the new receipt.
#[derive(Clone, Debug, Serialize)]
pub(crate) struct ResumeEvidence {
    /// SHA-256 of the prior receipt file itself, so the binding is traceable to
    /// an exact document rather than to "a receipt".
    pub(crate) prior_receipt_sha256: String,
    /// The payload hash the prior receipt recorded.
    pub(crate) prior_content_sha256: String,
    /// The payload hash measured from the local file during this run.
    pub(crate) rehashed_content_sha256: String,
}

/// Prior receipts trusted for this manifest.
pub(crate) struct TrustedReceipt {
    receipt_sha256: String,
    by_key: BTreeMap<String, PriorObject>,
}

impl TrustedReceipt {
    /// Loads a prior receipt and establishes that it speaks about this run.
    ///
    /// The schema, the writing tool, and the manifest hash are all checked
    /// before any record is indexed. A receipt from a different manifest
    /// describes different objects, and a receipt from a different tool version
    /// may have meant something different by the same field names.
    pub(crate) fn load(path: &Path, manifest_sha256: &str, tool: &str) -> Result<Self> {
        let bytes = read_bounded(path, MAX_RECEIPT_BYTES, "prior acquisition receipt")?;
        let receipt_sha256 = sha256_lower_hex(&bytes);
        let receipt: PriorReceipt = serde_json::from_slice(&bytes)
            .with_context(|| format!("parse prior acquisition receipt {}", path.display()))?;

        ensure!(
            receipt.schema_version == ACQUISITION_RECEIPT_SCHEMA,
            "prior receipt {} declares schema {:?}, expected {ACQUISITION_RECEIPT_SCHEMA:?}",
            path.display(),
            receipt.schema_version
        );
        ensure!(
            receipt.acquisition_tool == tool,
            "prior receipt {} was written by {:?}, expected {tool:?}",
            path.display(),
            receipt.acquisition_tool
        );
        ensure!(
            receipt.manifest_sha256 == manifest_sha256,
            "prior receipt {} is for manifest {}, but this run is for {manifest_sha256}",
            path.display(),
            receipt.manifest_sha256
        );

        let mut by_key = BTreeMap::new();
        for object in receipt.objects {
            if !PROMOTED_STATUSES.contains(&object.status.as_str()) {
                continue;
            }
            if object.content_sha256.is_none() {
                continue;
            }
            if let Some(previous) = by_key.insert(object.key.clone(), object) {
                // Two promoted records for one key would leave the choice of
                // which to trust to map ordering.
                bail!(
                    "prior receipt {} records object {} more than once",
                    path.display(),
                    previous.key
                );
            }
        }
        Ok(Self {
            receipt_sha256,
            by_key,
        })
    }

    /// The hash of the receipt document itself.
    pub(crate) fn receipt_sha256(&self) -> &str {
        &self.receipt_sha256
    }

    /// The payload hash this receipt binds to an object, if it binds one.
    ///
    /// Every field the issue requires is compared here, and a disagreement is
    /// an error rather than a miss: a receipt that names this key but describes
    /// a different size, path, or provenance is evidence that something is
    /// wrong, not evidence that there is no receipt.
    fn bound_hash(
        &self,
        object: &PlannedObject,
        relative_display: &str,
        expected_size: u64,
    ) -> Result<Option<&str>> {
        let Some(prior) = self.by_key.get(&object.key) else {
            return Ok(None);
        };
        ensure!(
            prior.expected_size_bytes == expected_size,
            "prior receipt binds {} at {} bytes but this manifest measures {expected_size}",
            object.key,
            prior.expected_size_bytes
        );
        ensure!(
            prior.storage_relative_path == relative_display,
            "prior receipt stores {} at {:?} but this run plans {relative_display:?}",
            object.key,
            prior.storage_relative_path
        );
        ensure!(
            prior.source_terms_id == object.source_terms_id,
            "prior receipt acquired {} under terms {:?} but this run declares {:?}",
            object.key,
            prior.source_terms_id,
            object.source_terms_id
        );
        ensure!(
            prior.evidence_population == object.evidence_population,
            "prior receipt assigns {} to population {:?} but this run declares {:?}",
            object.key,
            prior.evidence_population,
            object.evidence_population
        );
        ensure!(
            prior.storage_namespace == object.storage_namespace,
            "prior receipt stores {} in namespace {:?} but this run declares {:?}",
            object.key,
            prior.storage_namespace,
            object.storage_namespace
        );
        let hash = prior
            .content_sha256
            .as_deref()
            .context("indexed prior record lost its payload hash")?;
        Ok(Some(hash))
    }
}

/// A local payload proven to be the object a prior receipt authorized.
#[derive(Debug)]
pub(crate) struct VerifiedPayload {
    pub(crate) size_bytes: u64,
    pub(crate) content_sha256: String,
    pub(crate) evidence: ResumeEvidence,
}

/// Decides what to do about a payload that may already be on disk.
///
/// `Ok(None)` means there is nothing there and the object should be fetched.
/// `Ok(Some(_))` means a prior receipt binds the exact bytes present. Every
/// other situation is an error, because every other situation is one where
/// this program would have to guess.
pub(crate) fn verify_existing(
    root: &Path,
    relative: &Path,
    expected: u64,
    object: &PlannedObject,
    trusted: Option<&TrustedReceipt>,
) -> Result<Option<VerifiedPayload>> {
    let path = root.join(relative);
    let metadata = match std::fs::metadata(&path) {
        Ok(metadata) => metadata,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(source).with_context(|| format!("inspect existing {}", path.display()));
        }
    };
    ensure!(
        metadata.is_file(),
        "existing corpus path is not a regular file: {}",
        path.display()
    );

    let relative_display = display_path(relative);
    let Some(trusted) = trusted else {
        bail!(
            "{} already exists but no prior acquisition receipt was supplied; \
             pass --prior-receipt to reuse it, or move it aside. Refusing to \
             reuse unverified content or to overwrite it.",
            path.display()
        );
    };
    let Some(prior_hash) = trusted.bound_hash(object, &relative_display, expected)? else {
        bail!(
            "{} already exists but the prior receipt does not record a completed \
             acquisition of {}. Refusing to reuse unverified content or to \
             overwrite it.",
            path.display(),
            object.key
        );
    };

    ensure!(
        metadata.len() == expected,
        "existing object {} is {} bytes but the manifest measured {expected}; \
         refusing to replace it",
        path.display(),
        metadata.len()
    );

    let (total, measured) = rehash(&path)?;
    ensure!(
        total == expected,
        "existing object {} changed size while being verified",
        path.display()
    );
    ensure!(
        measured == prior_hash,
        "existing object {} hashes to {measured} but the prior receipt recorded \
         {prior_hash}; refusing to reuse or replace it",
        path.display()
    );

    Ok(Some(VerifiedPayload {
        size_bytes: total,
        content_sha256: measured.clone(),
        evidence: ResumeEvidence {
            prior_receipt_sha256: trusted.receipt_sha256.clone(),
            prior_content_sha256: prior_hash.to_owned(),
            rehashed_content_sha256: measured,
        },
    }))
}

/// Renders a relative path the way the receipt records it.
pub(crate) fn display_path(relative: &Path) -> String {
    relative.display().to_string().replace('\\', "/")
}

/// Streams a file and returns its byte count and lower-hex SHA-256.
fn rehash(path: &PathBuf) -> Result<(u64, String)> {
    use sha2::{Digest, Sha256};

    let mut file = File::open(path).with_context(|| format!("open existing {}", path.display()))?;
    let mut digest = Sha256::new();
    let mut buffer = vec![0_u8; READ_VERIFY_BUFFER_BYTES];
    let mut total = 0_u64;
    loop {
        let count = file
            .read(&mut buffer)
            .with_context(|| format!("read existing {}", path.display()))?;
        if count == 0 {
            break;
        }
        digest.update(&buffer[..count]);
        total = total.saturating_add(u64::try_from(count).unwrap_or(0));
    }
    let hex = digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Ok((total, hex))
}
