//! Private, same-process projection of one regional observed-motion decision.
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

use eew_core::{
    ClockReading, DECISION_LIFECYCLE_RECORD_SCHEMA, DecisionLifecycleOwner,
    DecisionLifecycleRecord, DecisionPolicyClass, DecisionTargetRef,
};
use eew_domain::{ContentHash, MonotonicTimestamp};
use eew_protocol::{MonitoredSite, OpaqueId, ProductEnvelope, Revision, SitePersistencePolicy};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;

use super::HostObservedPolicy;

pub const SCHEMA: &str = "eew.backend-decision.current-site/1";
pub const PRODUCT_ID: &str = "site-policy.current";
/// The experimental observed-PGA profile offered to installed private sites.
pub const INSTALLED_OBSERVED_PROFILE: &str = "shakemon.experimental.pga-mmi5";

/// An explicit profile always takes precedence. The installed default may
/// bind an unassigned saved site, preserving its exact revision and hash.
pub(crate) fn matches_observed_profile(site: &MonitoredSite, profile: &str) -> bool {
    site.local_decision_profile_id.as_ref().map_or_else(
        || {
            site.persistence == SitePersistencePolicy::LocalFile
                && profile == INSTALLED_OBSERVED_PROFILE
        },
        |configured| configured.as_str() == profile,
    )
}
/// The opaque, persisted registry identity for the matching private policy target.
pub const WATCH_REGISTRY_LINEAGE: &str = "site.registry.identity";
const PENDING_CUTS: usize = 8;
const HEARTBEAT_INTERVAL_NANOS: u64 = 250_000_000;
pub const PUBLICATION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(1);
pub(crate) const MAX_WORKER_SILENCE_NANOS: u64 = 3_000_000_000;
/// How long a new grid revision waits for the worker's status for it, and a
/// status waits for its grid, so that both are published in one delta. The
/// worker evaluates a grid only after the grid is admitted, so its status
/// otherwise reaches the console after the grid it supersedes and the site
/// briefly shows its decision as unavailable.
pub(crate) const PARENT_PAIRING_NANOS: u64 = 800_000_000;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DirectMotionParent {
    pub product_id: OpaqueId,
    pub revision: Revision,
    pub payload_sha256: ContentHash,
}

impl DirectMotionParent {
    pub fn of(envelope: &ProductEnvelope) -> Result<Self, serde_json::Error> {
        Ok(Self {
            product_id: envelope.product_id.clone(),
            revision: envelope.revision,
            payload_sha256: ContentHash::from_bytes(
                Sha256::digest(serde_json::to_vec(&envelope.payload)?).into(),
            ),
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnavailableReason {
    AwaitingDecision,
    RegistryMismatch,
    ParentUnavailable,
    LeaseElapsed,
    WorkerUnavailable,
    ClockUnavailable,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum CurrentSiteDecisionStatus {
    Active {
        record: DecisionLifecycleRecord,
        parent: DirectMotionParent,
        cut_sha256: ContentHash,
        valid_until_monotonic: MonotonicTimestamp,
        valid_until_utc_nanos: i64,
    },
    Terminal {
        record: DecisionLifecycleRecord,
        cut_sha256: ContentHash,
    },
    EvaluatedBelowThreshold {
        parent: DirectMotionParent,
        cut_sha256: ContentHash,
        evaluation_sha256: ContentHash,
        score: f64,
        issue_score: f64,
        evaluated_at: ClockReading,
        valid_until_monotonic: MonotonicTimestamp,
        valid_until_utc_nanos: i64,
    },
    Unavailable {
        reason: UnavailableReason,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CurrentSiteDecision {
    pub schema_version: String,
    pub site_id: OpaqueId,
    pub site_revision: Revision,
    pub site_snapshot_sha256: ContentHash,
    pub profile_id: String,
    pub policy_sha256: ContentHash,
    pub status: CurrentSiteDecisionStatus,
    pub experimental: bool,
    pub warning_capability: bool,
    pub protective_action_capability: bool,
}

impl CurrentSiteDecision {
    fn matching_target(&self, site: &MonitoredSite) -> Option<DecisionTargetRef> {
        let identity_sha256 = super::site_identity(site.site_id.as_str()).ok()?;
        let encoded_site = serde_json::to_vec(site).ok()?;
        let snapshot_sha256 = ContentHash::from_bytes(Sha256::digest(encoded_site).into());
        (site.active
            && site.site_id == self.site_id
            && site.revision == self.site_revision
            && matches_observed_profile(site, &self.profile_id)
            && snapshot_sha256 == self.site_snapshot_sha256)
            .then_some(DecisionTargetRef {
                identity_sha256,
                snapshot_sha256,
            })
    }

    pub fn matches_site(&self, site: &MonitoredSite) -> bool {
        self.matching_target(site).is_some()
    }

    /// Validate the original policy record and target against this published site.
    pub fn record_matches_site(&self, site: &MonitoredSite) -> bool {
        let record = match &self.status {
            CurrentSiteDecisionStatus::Active { record, .. }
            | CurrentSiteDecisionStatus::Terminal { record, .. } => record,
            _ => return false,
        };
        let Some(target) = self.matching_target(site) else {
            return false;
        };
        record.schema_version == DECISION_LIFECYCLE_RECORD_SCHEMA
            && record.evidence_class == eew_domain::EvidenceClass::ComponentOnly
            && record.basis.policy_class == DecisionPolicyClass::Human
            && record.basis.policy_sha256 == self.policy_sha256
            && record.basis.targets == [target]
    }
}

impl CurrentSiteDecisionStatus {
    /// The grid revision an assessment was evaluated on.
    pub fn parent(&self) -> Option<&DirectMotionParent> {
        match self {
            Self::Active { parent, .. } | Self::EvaluatedBelowThreshold { parent, .. } => {
                Some(parent)
            }
            Self::Terminal { .. } | Self::Unavailable { .. } => None,
        }
    }
}

pub fn below_issue_threshold(score: f64, issue_score: f64) -> bool {
    score.is_finite() && score >= 0.0 && issue_score.is_finite() && score < issue_score
}

struct Progress {
    failed: AtomicBool,
    last_seen_nanos: AtomicU64,
}

pub struct RegionalDecisionSender {
    tx: mpsc::Sender<CurrentSiteDecisionStatus>,
    progress: Arc<Progress>,
}

pub struct RegionalDecisionReceiver {
    rx: mpsc::Receiver<CurrentSiteDecisionStatus>,
    progress: Arc<Progress>,
    pub(crate) site: MonitoredSite,
    pub(crate) profile_id: String,
    pub(crate) policy_sha256: ContentHash,
    pub(crate) target: DecisionTargetRef,
    authority: ContentHash,
    clock_epoch: ContentHash,
    pub(crate) latest: Option<CurrentSiteDecisionStatus>,
    pub(crate) checked_parent: Option<DirectMotionParent>,
    last_heartbeat: MonotonicTimestamp,
    /// The worker's next status, read before it is applied.
    front: Option<CurrentSiteDecisionStatus>,
    /// When the front status was first left waiting for its grid revision.
    deferred_since: Option<MonotonicTimestamp>,
}

/// One optional observer of a configured policy owner in this clock domain.
pub fn regional_publication_channel(
    policy: &HostObservedPolicy,
    owner: &DecisionLifecycleOwner,
    started: MonotonicTimestamp,
) -> (RegionalDecisionSender, RegionalDecisionReceiver) {
    let (tx, rx) = mpsc::channel(PENDING_CUTS);
    let progress = Arc::new(Progress {
        failed: AtomicBool::new(false),
        last_seen_nanos: AtomicU64::new(started.nanos()),
    });
    (
        RegionalDecisionSender {
            tx,
            progress: progress.clone(),
        },
        RegionalDecisionReceiver {
            rx,
            progress,
            site: policy.site().clone(),
            profile_id: policy.profile().policy_id.clone(),
            policy_sha256: policy.policy_sha256(),
            target: policy.target(),
            authority: owner.authority_sha256(),
            clock_epoch: owner.recorded_clock_epoch_sha256(),
            latest: None,
            checked_parent: None,
            last_heartbeat: started,
            front: None,
            deferred_since: None,
        },
    )
}

impl RegionalDecisionSender {
    pub fn progress(&self, at: MonotonicTimestamp) {
        self.progress
            .last_seen_nanos
            .store(at.nanos(), Ordering::Release);
    }

    /// Called after the original numbered cut and any required acknowledgement.
    pub fn offer_admitted(&self, status: CurrentSiteDecisionStatus) {
        if !self.progress.failed.load(Ordering::Acquire) && self.tx.try_send(status).is_err() {
            self.progress.failed.store(true, Ordering::Release);
        }
    }

    pub fn fail(&self) {
        self.progress.failed.store(true, Ordering::Release);
    }
}

impl RegionalDecisionReceiver {
    pub(crate) fn next(&mut self) -> Option<CurrentSiteDecisionStatus> {
        self.deferred_since = None;
        self.front.take().or_else(|| self.rx.try_recv().ok())
    }

    /// The worker's next status without applying it.
    pub(crate) fn peek(&mut self) -> Option<&CurrentSiteDecisionStatus> {
        if self.front.is_none() {
            self.front = self.rx.try_recv().ok();
        }
        self.front.as_ref()
    }

    /// Whether the next status should wait for the grid revision it was
    /// evaluated on, which `published` gives for its product. The wait is
    /// bounded; a status still waiting after that interval is applied as before.
    pub(crate) fn defers_next(
        &mut self,
        published: impl Fn(&OpaqueId) -> Option<Revision>,
        now: MonotonicTimestamp,
    ) -> bool {
        let ahead = self
            .peek()
            .and_then(CurrentSiteDecisionStatus::parent)
            .is_some_and(|parent| {
                published(&parent.product_id).is_none_or(|at| at < parent.revision)
            });
        if !ahead {
            return false;
        }
        let since = *self.deferred_since.get_or_insert(now);
        now.nanos().saturating_sub(since.nanos()) < PARENT_PAIRING_NANOS
    }

    /// The grid revision the current status was evaluated on.
    pub(crate) fn latest_parent(&self) -> Option<&DirectMotionParent> {
        self.latest
            .as_ref()
            .and_then(CurrentSiteDecisionStatus::parent)
    }

    pub(crate) fn healthy(&self, now: MonotonicTimestamp) -> bool {
        !self.failed() && !self.closed() && self.progressing(now)
    }

    pub(crate) fn failed(&self) -> bool {
        self.progress.failed.load(Ordering::Acquire)
    }

    pub(crate) fn refuse(&self) {
        self.progress.failed.store(true, Ordering::Release);
    }

    pub(crate) fn closed(&self) -> bool {
        self.rx.is_closed()
    }

    pub(crate) fn progressing(&self, now: MonotonicTimestamp) -> bool {
        now.nanos()
            .saturating_sub(self.progress.last_seen_nanos.load(Ordering::Acquire))
            < MAX_WORKER_SILENCE_NANOS
    }

    pub(crate) fn heartbeat_due(&mut self, now: MonotonicTimestamp) -> bool {
        if now.nanos().saturating_sub(self.last_heartbeat.nanos()) < HEARTBEAT_INTERVAL_NANOS {
            return false;
        }
        self.last_heartbeat = now;
        true
    }

    pub(crate) fn valid_record(&self, record: &DecisionLifecycleRecord) -> bool {
        record.basis.policy_class == DecisionPolicyClass::Human
            && record.identity.decision_id.authority_sha256 == self.authority
            && record.clock_epoch_sha256 == self.clock_epoch
            && record.basis.policy_sha256 == self.policy_sha256
            && record.basis.targets == [self.target]
            && record.evidence_class == eew_domain::EvidenceClass::ComponentOnly
    }
}
