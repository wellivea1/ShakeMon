//! Clock retirement of the exact published state from a stopped regional producer.

use super::{MAX_LIVE_LEDGER_GENERATION, decision_ledger_predecessors, decision_ledger_root};
use anyhow::{Context, Result, ensure};
use eew_backend::decision::{BackendDecision, DecisionView};
use eew_capture::ImmutableObjectWriter;
use eew_core::{Clock, ClockReading, DecisionLifecycleProducer};
use eew_domain::ContentHash;
use eew_protocol::BackendMode;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::Arc,
};

pub const FILE: &str = "clock-recovery.json";
pub const MAX_BYTES: u64 = 4 * 1024 * 1024;
const LEGACY_SCHEMA: &str = "eew.development-regional.observed-policy-clock-recovery/1";
const SCHEMA: &str = "eew.development-regional.observed-policy-clock-recovery/2";
const STAGED: &str = "published-predecessor-decisions";
const STAGED_ANCESTORS: &str = "published-predecessor-ancestors";
const RETIRED: &str = "retired-predecessor-decisions";
const LIVE_WRITER_LOCK: &str = ".eew-observed-policy.lock";

pub(crate) fn reserve_live_writer(publication: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(publication.join(LIVE_WRITER_LOCK))?;
    file.try_lock()
        .context("regional policy publication already has a writer")?;
    Ok(file)
}

fn stopped_predecessor_guard(publication: &Path) -> Result<Option<File>> {
    let path = publication.join(LIVE_WRITER_LOCK);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        // Older publications are guarded by their original ledger writer lock.
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    ensure!(
        metadata.file_type().is_file() && metadata.len() == 0,
        "invalid regional policy writer lock"
    );
    let file = OpenOptions::new().read(true).write(true).open(path)?;
    file.try_lock()
        .context("regional policy predecessor is still running")?;
    Ok(Some(file))
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Pin {
    pub declaration_sha256: ContentHash,
    pub cut: u64,
    pub cut_sha256: ContentHash,
}

/// The CLI supplies this only after replaying the pinned publication.
pub struct Predecessor {
    pub root: PathBuf,
    pub pin: Pin,
    pub view: DecisionView,
    pub ledger_generation: u8,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Retirement {
    schema_version: String,
    pub predecessor: Pin,
    pub new_declaration_sha256: ContentHash,
    pub acknowledged_at: ClockReading,
    pub decision_view: DecisionView,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    predecessor_ledger_generation: Option<u8>,
    warning_capability: bool,
}

fn registration_path(root: &Path, declaration: ContentHash) -> Result<PathBuf> {
    let parent = root
        .parent()
        .context("regional policy predecessor needs a run directory")?;
    Ok(parent.join(format!(
        "regional-policy-retirement-{}.sha256",
        declaration.to_hex()
    )))
}

pub fn verify_registration(root: &Path, pin: Pin, hash: ContentHash) -> Result<()> {
    let path = registration_path(root, pin.declaration_sha256)?;
    ensure!(
        fs::symlink_metadata(&path)?.file_type().is_file()
            && crate::recorded_regional::read_bounded(&path, 64)? == hash.to_hex().as_bytes(),
        "regional policy retirement differs from its registered recovery"
    );
    Ok(())
}

pub fn require_unretired(root: &Path, declaration: ContentHash) -> Result<()> {
    match fs::symlink_metadata(registration_path(root, declaration)?) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
        Ok(_) => anyhow::bail!("regional policy predecessor already has a registered retirement"),
    }
}

impl Predecessor {
    pub(crate) fn register_retirement(&self, hash: ContentHash) -> Result<()> {
        let path = registration_path(&self.root, self.pin.declaration_sha256)?;
        let mut writer = ImmutableObjectWriter::create(
            path.parent()
                .context("regional policy retirement needs a run directory")?,
            path.file_name()
                .and_then(|name| name.to_str())
                .context("regional policy retirement filename")?,
        )?;
        writer.write(hash.to_hex().as_bytes())?;
        if let Err(error) = writer.promote() {
            verify_registration(&self.root, self.pin, hash)
                .context(error)
                .context("register regional policy retirement")?;
        }
        Ok(())
    }

    pub(crate) fn retire(
        &self,
        publication: &Path,
        new_declaration_sha256: ContentHash,
        minimum_free: u64,
        software_sha256: ContentHash,
        clock: Arc<dyn Clock>,
    ) -> Result<Retirement> {
        let _stopped = stopped_predecessor_guard(&self.root)?;
        let staged = publication.join(STAGED);
        let successor = publication.join(RETIRED);
        let generation = self.ledger_generation;
        ensure!(
            generation <= MAX_LIVE_LEDGER_GENERATION,
            "regional policy ledger generation exceeds recovery bound"
        );
        let ancestor_root = publication.join(STAGED_ANCESTORS);
        let staged_ancestors = decision_ledger_predecessors(&ancestor_root, generation);
        let mut settings = self.view.current_writer.clone();
        let peak_ledgers = u64::from(generation) + 2;
        let control_bytes = u64::try_from(settings.max_commits)?
            .checked_add(4)
            .and_then(|count| count.checked_mul(16_384))
            .and_then(|bytes| bytes.checked_mul(u64::from(generation) + 1))
            .context("regional policy recovery control capacity overflow")?;
        let reserve = settings
            .max_storage_bytes
            .checked_mul(peak_ledgers)
            .and_then(|bytes| bytes.checked_add(control_bytes))
            .and_then(|bytes| bytes.checked_add(MAX_BYTES))
            .and_then(|bytes| bytes.checked_add(minimum_free))
            .context("regional policy recovery capacity overflow")?;
        ensure!(
            fs4::available_space(publication)? >= reserve,
            "regional policy recovery free space"
        );
        fs::create_dir(&staged)?;
        if !staged_ancestors.is_empty() {
            fs::create_dir(&ancestor_root)?;
            for path in &staged_ancestors {
                fs::create_dir(path)?;
            }
        }
        BackendDecision::stage_published_prefix_with_predecessors(
            &decision_ledger_root(&self.root, generation),
            &staged,
            &self.view,
            &decision_ledger_predecessors(&self.root, generation),
            &staged_ancestors,
        )?;
        settings.producer = DecisionLifecycleProducer {
            software_sha256,
            configuration_sha256: settings.producer.configuration_sha256,
        };
        let before = clock.now()?;
        let clock_epoch = ContentHash::from_bytes(
            Sha256::digest(serde_json::to_vec(&(
                SCHEMA,
                self.pin,
                new_declaration_sha256,
                before,
            ))?)
            .into(),
        );
        drop(BackendDecision::continue_registered(
            &staged,
            self.view.registration_sha256,
            self.view.acknowledged_head,
            &staged_ancestors,
            &successor,
            settings.producer,
        )?);
        let mut predecessors = staged_ancestors;
        predecessors.push(staged);
        let decision = BackendDecision::open_or_create_with_predecessors(
            &successor,
            settings,
            self.view.authority_sha256,
            clock_epoch,
            clock.clone(),
            &predecessors,
        )?;
        let acknowledged_at = clock.now()?;
        let decision_view = decision.view(BackendMode::LiveShadow)?;
        decision.close_blocking()?;
        let retirement = Retirement {
            schema_version: SCHEMA.to_owned(),
            predecessor: self.pin,
            new_declaration_sha256,
            acknowledged_at,
            decision_view,
            predecessor_ledger_generation: (generation > 0).then_some(generation),
            warning_capability: false,
        };
        retirement.verify(publication, self.pin, &self.view, generation)?;
        Ok(retirement)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_live_publication_blocks_clock_retirement_across_ledger_segments() -> Result<()> {
        let root = tempfile::tempdir()?;
        assert!(stopped_predecessor_guard(root.path())?.is_none());
        let writer = reserve_live_writer(root.path())?;
        assert!(stopped_predecessor_guard(root.path()).is_err());
        drop(writer);
        let stopped = stopped_predecessor_guard(root.path())?.context("missing writer lock")?;
        assert!(stopped_predecessor_guard(root.path()).is_err());
        drop(stopped);
        assert!(stopped_predecessor_guard(root.path())?.is_some());
        Ok(())
    }
}

impl Retirement {
    /// Published /1 retirement artifacts keep their original signed envelope.
    #[must_use]
    pub fn signed_successor_declaration(&self) -> Option<ContentHash> {
        (self.schema_version == SCHEMA).then_some(self.new_declaration_sha256)
    }

    /// Verify the terminal branch from the same published predecessor.
    pub fn verify(
        &self,
        publication: &Path,
        pin: Pin,
        prior: &DecisionView,
        generation: u8,
    ) -> Result<()> {
        ensure!(
            matches!(self.schema_version.as_str(), SCHEMA | LEGACY_SCHEMA)
                && self.predecessor == pin
                && generation <= MAX_LIVE_LEDGER_GENERATION
                && self.predecessor_ledger_generation == (generation > 0).then_some(generation)
                && !self.warning_capability,
            "regional policy recovery declaration differs"
        );
        let owner = self
            .decision_view
            .recorded_owner()?
            .context("regional policy recovery checkpoint missing")?;
        ensure!(
            owner
                .last_processed_monotonic()
                .is_some_and(|last| last <= self.acknowledged_at.monotonic),
            "regional policy recovery acknowledgement clock differs"
        );
        BackendDecision::verify_published_recovery_with_predecessors(
            &publication.join(STAGED),
            prior,
            &publication.join(RETIRED),
            &self.decision_view,
            &decision_ledger_predecessors(&publication.join(STAGED_ANCESTORS), generation),
        )?;
        Ok(())
    }
}
