//! One private site's observed-motion rule on independently sampled host clocks.
use super::{
    ConditionUnavailable, PolicyProfile, PolicyScore, RecordedObservedPolicy, observed_score,
    recorded, site_identity,
};
use crate::{BackendError, site::motion};
use eew_core::{ClockReading, DecisionTargetRef};
use eew_domain::{ContentHash, EvidenceClass, MonotonicTimestamp};
use eew_products::{
    geometry::GeoPoint,
    site_motion::{MotionTrack, PointResult},
};
use eew_protocol::{MonitoredSite, ProductEnvelope, ProtocolTimestamp};
use serde::Serialize;
use sha2::{Digest, Sha256};

pub struct HostObservedPolicy {
    site: MonitoredSite,
    profile: PolicyProfile,
    policy_sha256: ContentHash,
    target: DecisionTargetRef,
    point: GeoPoint,
}

#[derive(Serialize)]
pub struct HostReference {
    schema_version: &'static str,
    site_id: String,
    site_revision: u64,
    site_snapshot_sha256: ContentHash,
    evaluated_at: ClockReading,
    track: Option<MotionTrack>,
    host_utc_qualified: bool,
    warning_capability: bool,
}

#[derive(Serialize)]
pub struct HostAssessment {
    pub schema_version: &'static str,
    pub evaluated_at: ClockReading,
    pub policy_sha256: ContentHash,
    pub target: DecisionTargetRef,
    pub reference_payload_sha256: ContentHash,
    pub parent_payload_sha256: Option<ContentHash>,
    pub score: PolicyScore,
    pub valid_until_monotonic: Option<MonotonicTimestamp>,
    pub valid_until_utc_nanos: Option<i64>,
    pub warning_capability: bool,
}

fn error(reason: impl std::fmt::Display) -> BackendError {
    crate::site::SiteRegistryError::Projection {
        reason: reason.to_string(),
    }
    .into()
}
fn digest(value: &impl Serialize) -> Result<ContentHash, BackendError> {
    Ok(ContentHash::from_bytes(
        Sha256::digest(serde_json::to_vec(value).map_err(error)?).into(),
    ))
}

impl HostObservedPolicy {
    pub fn new(bytes: &[u8], origin: ClockReading) -> Result<Self, BackendError> {
        if bytes.len() > RecordedObservedPolicy::MAX_CONFIG_BYTES {
            return Err(error("regional observed policy configuration byte limit"));
        }
        let recorded::Configuration {
            site,
            policy,
            evidence_class,
        } = serde_json::from_slice(bytes).map_err(error)?;
        site.validate().map_err(error)?;
        policy.validate().map_err(error)?;
        if evidence_class != EvidenceClass::ComponentOnly
            || !recorded::observed_only(&policy)
            || !site.active
            || site.updated_utc > ProtocolTimestamp::from_utc(origin.utc.utc())
        {
            return Err(error(
                "regional policy requires component evidence and one active site with one observed human profile",
            ));
        }
        let profile = policy
            .profiles
            .into_iter()
            .next()
            .ok_or_else(|| error("missing observed profile"))?;
        if site
            .local_decision_profile_id
            .as_ref()
            .is_some_and(|id| id.as_str() != profile.policy_id)
        {
            return Err(error("regional site policy profile differs"));
        }
        let point =
            GeoPoint::new(site.latitude_degrees, site.longitude_degrees, 0.0).map_err(error)?;
        Ok(Self {
            target: DecisionTargetRef {
                identity_sha256: site_identity(site.site_id.as_str())?,
                snapshot_sha256: digest(&site)?,
            },
            policy_sha256: digest(&profile)?,
            site,
            profile,
            point,
        })
    }

    pub fn site(&self) -> &MonitoredSite {
        &self.site
    }
    pub fn profile(&self) -> &PolicyProfile {
        &self.profile
    }
    pub fn policy_sha256(&self) -> ContentHash {
        self.policy_sha256
    }
    pub fn target(&self) -> DecisionTargetRef {
        self.target
    }

    /// Parents are the complete direct-grid head set accepted by the upstream journal.
    pub fn assess(
        &self,
        parents: &[ProductEnvelope],
        reading: ClockReading,
    ) -> Result<(HostReference, HostAssessment), BackendError> {
        if parents.len() > 2 {
            return Err(error("regional policy direct grid head limit"));
        }
        let now = reading.utc.utc().unix_nanos();
        let mut track = None;
        let mut parent_payload_sha256 = None;
        let mut score = PolicyScore::unavailable(
            ConditionUnavailable::ReferenceUnavailable,
            self.profile.measure.units(),
        );
        let mut lease = 0;
        let mut measures = Vec::new();
        for parent in parents {
            let (candidate, frame) = motion::host_direct_track(parent, &self.point, now)?;
            let timing = frame
                .live_timing
                .as_ref()
                .ok_or_else(|| error("missing original live grid timing"))?;
            if measures.contains(&frame.measure) {
                return Err(error("duplicate regional grid measure"));
            }
            measures.push(frame.measure);
            if frame.measure != self.profile.measure {
                continue;
            }
            parent_payload_sha256 =
                Some(ContentHash::from_hex(&candidate.parent_payload_sha256).map_err(error)?);
            let utc_remaining = frame
                .expiry_unix_nanos
                .checked_sub(now)
                .and_then(|n| u64::try_from(n).ok())
                .unwrap_or(0);
            let mono_remaining = timing
                .expiry_monotonic
                .nanos()
                .saturating_sub(reading.monotonic.nanos());
            score = PolicyScore::unavailable(
                ConditionUnavailable::InputLeaseUnavailable,
                self.profile.measure.units(),
            );
            if timing.completed_monotonic <= reading.monotonic
                && frame.available_at_unix_nanos <= now
                && utc_remaining > 0
                && mono_remaining > 0
                && let PointResult::DirectMotion { cell } = &candidate.result
            {
                score = observed_score(
                    &self.profile,
                    &candidate,
                    cell,
                    Some(&frame),
                    now,
                    now,
                    EvidenceClass::ComponentOnly,
                );
                let age_remaining = cell
                    .oldest_data_age_nanos
                    .and_then(|age| frame.config.maximum_data_age_nanos.checked_sub(age))
                    .and_then(|n| u64::try_from(n).ok())
                    .unwrap_or(0);
                if score.value.is_some() {
                    lease = self
                        .profile
                        .maximum_lease_nanos
                        .min(utc_remaining)
                        .min(mono_remaining)
                        .min(age_remaining);
                }
            }
            track = Some(candidate);
        }
        let reference = HostReference {
            schema_version: "eew.regional-observed-site-reference/1",
            site_id: self.site.site_id.as_str().to_owned(),
            site_revision: self.site.revision.get(),
            site_snapshot_sha256: self.target.snapshot_sha256,
            evaluated_at: reading,
            track,
            host_utc_qualified: false,
            warning_capability: false,
        };
        let (valid_until_monotonic, valid_until_utc_nanos) = if lease > 0 {
            (
                Some(MonotonicTimestamp::from_nanos(
                    reading
                        .monotonic
                        .nanos()
                        .checked_add(lease)
                        .ok_or_else(|| error("regional policy deadline overflow"))?,
                )),
                Some(
                    now.checked_add(i64::try_from(lease).map_err(error)?)
                        .ok_or_else(|| error("regional policy UTC bound overflow"))?,
                ),
            )
        } else {
            (None, None)
        };
        let evaluation = HostAssessment {
            schema_version: "eew.regional-observed-policy-evaluation/1",
            evaluated_at: reading,
            policy_sha256: self.policy_sha256,
            target: self.target,
            reference_payload_sha256: digest(&reference)?,
            parent_payload_sha256,
            score,
            valid_until_monotonic,
            valid_until_utc_nanos,
            warning_capability: false,
        };
        Ok((reference, evaluation))
    }
}
