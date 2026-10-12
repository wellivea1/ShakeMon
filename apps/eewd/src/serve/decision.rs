//! Explicit offline decision storage and a separately requested authored demo.

use super::{content_hash, current_binary_hash, runtime_identity};
use anyhow::{Context, Result};
use eew_backend::{
    BackendService,
    decision::{BackendDecision, BackendDecisionSettings},
};
use eew_core::{
    DecisionBasis, DecisionDraft, DecisionLifecycleCommand, DecisionLifecycleProducer,
    DecisionPolicyClass, DecisionTargetRef,
};
use eew_domain::{DurationNanos, EvidenceClass};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Debug, clap::Args)]
pub struct DecisionOptions {
    /// Explicit private decision registration/ledger root for the offline backend.
    #[arg(long, requires = "serve", conflicts_with_all = ["development_capture", "dry_run"])]
    pub decision_root: Option<PathBuf>,
    /// Retained decision predecessor roots in oldest-to-newest order (at most seven).
    #[arg(long, requires = "decision_root", conflicts_with_all = ["decision_demo", "development_capture", "dry_run"])]
    pub decision_predecessor_root: Vec<PathBuf>,
    /// Issue one authored synthetic bookkeeping decision with a two-second lease.
    /// Requires a new absent root; no scientific policy or notification is enabled.
    #[arg(long, requires = "decision_root", conflicts_with_all = ["development_capture", "dry_run"])]
    pub decision_demo: bool,
}

impl DecisionOptions {
    pub fn validate(&self, event_root: Option<&Path>, predecessors: &[PathBuf]) -> Result<()> {
        if self.decision_demo {
            anyhow::ensure!(
                self.decision_root.as_ref().is_some_and(|root| {
                    std::fs::symlink_metadata(root)
                        .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
                }),
                "authored decision demo requires a new absent root"
            );
        }
        anyhow::ensure!(
            self.decision_predecessor_root.len()
                < usize::from(eew_core::MAX_DECISION_LIFECYCLE_JOURNALS),
            "too many decision predecessor roots"
        );
        let Some(root) = &self.decision_root else {
            anyhow::ensure!(
                self.decision_predecessor_root.is_empty(),
                "decision predecessors require a decision root"
            );
            return Ok(());
        };
        let roots = std::iter::once(root)
            .chain(&self.decision_predecessor_root)
            .map(|root| intended_path(root))
            .collect::<Result<Vec<_>>>()?;
        for (index, root) in roots.iter().enumerate() {
            for other in &roots[..index] {
                anyhow::ensure!(
                    !within(root, other) && !within(other, root),
                    "decision storage roots must be separate and non-nested"
                );
            }
        }
        anyhow::ensure!(
            predecessors.len() < usize::from(eew_core::MAX_EVENT_LIFECYCLE_JOURNALS),
            "too many event predecessor roots"
        );
        for root in &roots {
            for other in event_root
                .into_iter()
                .chain(predecessors.iter().map(PathBuf::as_path))
            {
                let other = intended_path(other)?;
                anyhow::ensure!(
                    !within(root, &other) && !within(&other, root),
                    "decision and event storage roots must be separate and non-nested"
                );
            }
        }
        Ok(())
    }

    pub async fn attach(self, service: &mut BackendService) -> Result<()> {
        let Some(root) = self.decision_root else {
            return Ok(());
        };
        let demo = self.decision_demo;
        let predecessors = self.decision_predecessor_root;
        let authority = content_hash(runtime_identity("decision-authority").as_bytes());
        let epoch = content_hash(runtime_identity("decision-clock-epoch").as_bytes());
        let mut manager = tokio::task::spawn_blocking(move || -> Result<BackendDecision> {
            let mut settings = BackendDecisionSettings {
                evidence_class: EvidenceClass::SyntheticFaultInjection,
                producer: DecisionLifecycleProducer {
                    software_sha256: current_binary_hash()?,
                    configuration_sha256: content_hash(b"pending decision configuration encoding"),
                },
                max_decisions: 128,
                max_targets: 64,
                max_evidence_refs: 64,
                max_event_refs: 16,
                max_commits: 4096,
                max_storage_bytes: 1_073_741_824,
            };
            settings.producer.configuration_sha256 = content_hash(&serde_json::to_vec(&(
                "eewd.offline-decision/1",
                settings.evidence_class,
                settings.max_decisions,
                settings.max_targets,
                settings.max_evidence_refs,
                settings.max_event_refs,
                settings.max_commits,
                settings.max_storage_bytes,
                demo.then_some("eewd.authored-decision-demo/1; two-second bookkeeping lease"),
            ))?);
            BackendDecision::open_or_create_with_predecessors(
                root,
                settings,
                authority,
                epoch,
                Arc::new(eew_core::SystemClock::new()),
                &predecessors,
            )
            .map_err(Into::into)
        })
        .await
        .context("join decision initialization")??;
        if demo {
            manager.submit(DecisionLifecycleCommand::Issue(DecisionDraft {
                basis: DecisionBasis {
                    policy_sha256: content_hash(b"eewd.authored-decision-demo/1; level 1 is bookkeeping only"),
                    evaluation_sha256: content_hash(b"eewd.authored-decision-demo/1; caller-authored issue without scientific evaluation"),
                    policy_class: DecisionPolicyClass::Human,
                    targets: vec![DecisionTargetRef {
                        identity_sha256: content_hash(b"eewd.authored-decision-demo/1; placeholder target"),
                        snapshot_sha256: content_hash(b"eewd.authored-decision-demo/1; placeholder target with no location or geometry"),
                    }],
                    evidence_refs: vec![content_hash(b"eewd.authored-decision-demo/1; synthetic bookkeeping; no observed motion or source")],
                    event_refs: vec![],
                }, level: 1, lease: DurationNanos::from_nanos(2_000_000_000),
            }))?;
        }
        let registration = manager.registration_sha256();
        let head = manager.head();
        let checkpoint = manager.checkpoint_sha256();
        service.attach_decisions(manager)?;
        tracing::info!(
            evidence_class = "synthetic_fault_injection",
            authored_demo = demo,
            scientific_policy = "unavailable",
            warning_capability = false,
            registration_sha256 = %registration.to_hex(),
            acknowledged_sequence = head.sequence,
            acknowledged_commit_sha256 = %head.commit_sha256.to_hex(),
            checkpoint_sha256 = %checkpoint.to_hex(),
            "backend decision registration and recovery admitted"
        );
        Ok(())
    }
}

// New storage roots require existing parents, matching create_dir in the owner.
// Resolve that parent before comparing, so relative paths and '..' aliases are
// checked before either owner creates files.
fn intended_path(path: &Path) -> Result<PathBuf> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => path
            .canonicalize()
            .context("resolve configured storage root"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let parent = path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            Ok(parent
                .canonicalize()
                .context("resolve new storage root parent")?
                .join(path.file_name().context("storage root needs a name")?))
        }
        Err(error) => Err(error).context("inspect configured storage root"),
    }
}
#[cfg(windows)]
fn within(path: &Path, root: &Path) -> bool {
    // Same conservative Windows spelling rule as the existing storage config.
    let path = path.to_string_lossy().replace('/', "\\").to_lowercase();
    let root = root.to_string_lossy().replace('/', "\\").to_lowercase();
    let root = root.trim_end_matches('\\');
    path == root || path.starts_with(&format!("{root}\\"))
}
#[cfg(not(windows))]
fn within(path: &Path, root: &Path) -> bool {
    path.starts_with(root)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decision_storage_refuses_nested_aliases_and_event_predecessors() -> Result<()> {
        let temp = tempfile::TempDir::new()?;
        let events = temp.path().join("events");
        std::fs::create_dir(&events)?;
        let options = DecisionOptions {
            decision_root: Some(events.join("decisions")),
            decision_demo: false,
            decision_predecessor_root: vec![],
        };
        assert!(options.validate(Some(&events), &[]).is_err());
        let alias = DecisionOptions {
            decision_root: Some(temp.path().join(".").join("events")),
            decision_demo: false,
            decision_predecessor_root: vec![],
        };
        assert!(alias.validate(None, std::slice::from_ref(&events)).is_err());
        let separate = DecisionOptions {
            decision_root: Some(temp.path().join("decisions")),
            decision_demo: false,
            decision_predecessor_root: vec![],
        };
        separate.validate(Some(&events), &[])?;
        assert!(!separate.decision_root.as_ref().context("root")?.exists());
        #[cfg(windows)]
        {
            let absent = temp.path().join("newroot");
            let alias = DecisionOptions {
                decision_root: Some(temp.path().join("NEWROOT")),
                decision_demo: false,
                decision_predecessor_root: vec![],
            };
            assert!(alias.validate(Some(&absent), &[]).is_err());
            assert!(!absent.exists());
        }
        Ok(())
    }
    #[test]
    fn decision_predecessors_refuse_aliases_overlap_and_excess_before_creation() -> Result<()> {
        let temp = tempfile::TempDir::new()?;
        let parent = temp.path().join("parent");
        std::fs::create_dir(&parent)?;
        let mut options = DecisionOptions {
            decision_root: Some(temp.path().join("child")),
            decision_demo: false,
            decision_predecessor_root: vec![parent.clone()],
        };
        options.validate(None, &[])?;
        assert!(options.validate(Some(&parent), &[]).is_err());
        assert!(
            options
                .validate(None, std::slice::from_ref(&parent))
                .is_err()
        );
        options
            .decision_predecessor_root
            .push(temp.path().join(".").join("parent"));
        assert!(options.validate(None, &[]).is_err());
        options.decision_predecessor_root = vec![parent; 8];
        assert!(options.validate(None, &[]).is_err());
        assert!(!options.decision_root.as_ref().context("root")?.exists());
        Ok(())
    }
}
