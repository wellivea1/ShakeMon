use eew_core::{ClockReading, DecisionLifecycleRecord};
use eew_domain::MonotonicTimestamp;
use eew_protocol::{
    Lifecycle, LineageKind, LineageReference, PRODUCT_ENVELOPE_SCHEMA, ProductEnvelope,
    ProductKind, ProtocolTimestamp, Revision, SitePersistencePolicy,
};

use super::{BackendError, BackendService, Change, Delta, ProductStore, identity, invalid};
use crate::{
    live_station::nowcast::RegionalNowcastReceiver,
    site::policy::current::{
        CurrentSiteDecision, CurrentSiteDecisionStatus as Status, DirectMotionParent, PRODUCT_ID,
        RegionalDecisionReceiver, SCHEMA, UnavailableReason as Reason, WATCH_REGISTRY_LINEAGE,
        below_issue_threshold, matches_observed_profile,
    },
};

impl BackendService {
    /// Attach the one explicitly configured site policy to its local observed-motion service.
    pub fn attach_development_regional_decision(
        &mut self,
        receiver: RegionalDecisionReceiver,
    ) -> Result<(), BackendError> {
        if !self.regional_station_monitor_attached() {
            return Err(invalid(
                "regional decision requires the regional station monitor",
            ));
        }
        let station = self
            .live_station
            .as_mut()
            .ok_or_else(|| invalid("regional decision requires a development station view"))?;
        if station.regional_decision.is_some() || station.regional_nowcast.is_none() {
            return Err(invalid(
                "regional decision requires its own direct-motion owner",
            ));
        }
        station.regional_decision = Some(receiver);
        self.pending_resnapshot = true;
        Ok(())
    }

    pub(in crate::service) fn poll_development_regional_decision(
        &mut self,
    ) -> Result<Option<Delta>, BackendError> {
        let Some(station) = self.live_station.as_mut() else {
            return Ok(None);
        };
        let Some(nowcast) = station.regional_nowcast.take() else {
            return Ok(None);
        };
        let result = self.poll_regional_decision(&nowcast);
        if let Some(station) = self.live_station.as_mut() {
            station.regional_nowcast = Some(nowcast);
        }
        result
    }

    fn poll_regional_decision(
        &mut self,
        nowcast: &RegionalNowcastReceiver,
    ) -> Result<Option<Delta>, BackendError> {
        if self
            .live_station
            .as_ref()
            .is_none_or(|s| s.regional_decision.is_none())
        {
            return Ok(None);
        }
        let now = self.publication_clock.now()?;
        let (product, needs_heartbeat) = self.regional_decision_product(nowcast, None, now)?;
        let Some(product) = product else {
            if needs_heartbeat
                && let Some(owner) = self
                    .live_station
                    .as_mut()
                    .and_then(|station| station.regional_decision.as_mut())
                && owner.heartbeat_due(now.monotonic)
            {
                // Advance the writer clock without revising the status or its evidence.
                return Ok(self.with_clock_if_continuous(None));
            }
            return Ok(None);
        };
        let mut next = self.store.fork_committed()?;
        let mut changes = Vec::new();
        super::regional_source::apply_product(&mut next, product, &mut changes)?;
        self.commit_regional_products(next, changes, now)
    }

    pub(super) fn project_regional_decision(
        &mut self,
        nowcast: &RegionalNowcastReceiver,
        store: &mut ProductStore,
        changes: &mut Vec<Change>,
        now: ClockReading,
    ) -> Result<(), BackendError> {
        if let (Some(product), _) = self.regional_decision_product(nowcast, Some(store), now)? {
            super::regional_source::apply_product(store, product, changes)?;
        }
        Ok(())
    }

    fn regional_decision_product(
        &mut self,
        nowcast: &RegionalNowcastReceiver,
        grid_cut: Option<&ProductStore>,
        now: ClockReading,
    ) -> Result<(Option<ProductEnvelope>, bool), BackendError> {
        let Some(owner) = self
            .live_station
            .as_mut()
            .and_then(|s| s.regional_decision.as_mut())
        else {
            return Ok((None, false));
        };
        let store = grid_cut.unwrap_or(&self.store);
        // A status for a grid revision not yet in this store waits for the
        // nowcast poll to publish both together.
        if !owner.failed()
            && !owner.defers_next(|id| store.get(id).map(|p| p.revision), now.monotonic)
            && let Some(status) = owner.next()
        {
            let accepted = match &status {
                Status::Active { record, .. } => {
                    !record.state.is_terminal() && owner.valid_record(record)
                }
                Status::Terminal { record, .. } => {
                    record.state.is_terminal() && owner.valid_record(record)
                }
                Status::EvaluatedBelowThreshold {
                    score, issue_score, ..
                } => below_issue_threshold(*score, *issue_score),
                Status::Unavailable {
                    reason: Reason::ParentUnavailable,
                } => true,
                Status::Unavailable { .. } => false,
            };
            if !accepted {
                owner.refuse();
            } else if match &owner.latest {
                Some(Status::Terminal { record, .. }) => replaces_terminal(record, &status),
                _ => true,
            } {
                owner.latest = Some(status);
            }
        }
        let matches_site = !self.sites.recovery_required()
            && self.sites.get(&owner.site.site_id) == Some(&owner.site)
            && owner.site.active
            && matches_observed_profile(&owner.site, &owner.profile_id);
        let status = if matches_site {
            current_status(owner, nowcast, store, now)
        } else {
            Status::Unavailable {
                reason: Reason::RegistryMismatch,
            }
        };
        let needs_heartbeat = matches!(
            &status,
            Status::Active { .. }
                | Status::EvaluatedBelowThreshold { .. }
                | Status::Unavailable {
                    reason: Reason::AwaitingDecision | Reason::ParentUnavailable,
                }
        );
        let payload = serde_json::to_value(CurrentSiteDecision {
            schema_version: SCHEMA.to_owned(),
            site_id: owner.site.site_id.clone(),
            site_revision: owner.site.revision,
            site_snapshot_sha256: owner.target.snapshot_sha256,
            profile_id: owner.profile_id.clone(),
            policy_sha256: owner.policy_sha256,
            status,
            experimental: true,
            warning_capability: false,
            protective_action_capability: false,
        })
        .map_err(|error| invalid(&error.to_string()))?;
        let lineage = if matches_site
            && owner.site.persistence == SitePersistencePolicy::LocalFile
            && let Some(registry) = self.sites.registry_identity()
        {
            vec![LineageReference {
                kind: LineageKind::Configuration,
                id: identity(WATCH_REGISTRY_LINEAGE)?,
                sha256: Some(registry),
            }]
        } else {
            Vec::new()
        };
        let id = identity(PRODUCT_ID)?;
        let previous = store.get(&id);
        if previous.is_some_and(|p| p.payload == payload && p.lineage == lineage) {
            return Ok((None, needs_heartbeat));
        }
        let at = ProtocolTimestamp::from_utc(now.utc.utc());
        let product = ProductEnvelope {
            schema_version: PRODUCT_ENVELOPE_SCHEMA.to_owned(),
            product_id: id,
            product_kind: ProductKind::DiagnosticEvent,
            payload_schema_version: SCHEMA.to_owned(),
            revision: previous.map_or(Ok(Revision::FIRST), |p| {
                p.revision.next().ok_or(BackendError::StreamEpochExhausted)
            })?,
            lifecycle: Lifecycle::Active,
            created_utc: previous.map_or(at, |p| p.created_utc),
            effective_utc: at,
            expiry_utc: None,
            producer: self.producer.clone(),
            lineage,
            status_reason: None,
            canonical_content: None,
            payload,
        };
        Ok((Some(product), needs_heartbeat))
    }
}

/// A terminal decision stays current until a newer decision arrives or the site
/// is evaluated after it on direct motion the terminal did not consider. The
/// terminal record itself remains in the decision ledger.
fn replaces_terminal(terminal: &DecisionLifecycleRecord, status: &Status) -> bool {
    match status {
        Status::Active { .. } | Status::Terminal { .. } => true,
        Status::EvaluatedBelowThreshold {
            parent,
            evaluated_at,
            ..
        } => {
            evaluated_at.monotonic > terminal.generated_at_monotonic
                && !terminal
                    .basis
                    .evidence_refs
                    .contains(&parent.payload_sha256)
        }
        Status::Unavailable { .. } => false,
    }
}

fn current_status(
    owner: &mut RegionalDecisionReceiver,
    nowcast: &RegionalNowcastReceiver,
    store: &ProductStore,
    now: ClockReading,
) -> Status {
    let unavailable = |reason| Status::Unavailable { reason };
    if let Some(status @ Status::Terminal { .. }) = &owner.latest {
        return status.clone();
    }
    if owner.failed() || owner.closed() || !owner.progressing(now.monotonic) {
        return unavailable(Reason::WorkerUnavailable);
    }
    let Some(status) = &owner.latest else {
        return unavailable(Reason::AwaitingDecision);
    };
    let (parent, started, deadline, deadline_utc) = match status {
        Status::Active {
            record,
            parent,
            valid_until_monotonic,
            valid_until_utc_nanos,
            ..
        } => {
            if *valid_until_monotonic > record.expires_at_monotonic {
                return unavailable(Reason::ClockUnavailable);
            }
            if !record.basis.evidence_refs.contains(&parent.payload_sha256) {
                return unavailable(Reason::ParentUnavailable);
            }
            (
                parent,
                ClockReading {
                    utc: record.generated_at_utc,
                    monotonic: record.generated_at_monotonic,
                },
                *valid_until_monotonic,
                *valid_until_utc_nanos,
            )
        }
        Status::EvaluatedBelowThreshold {
            parent,
            evaluated_at,
            valid_until_monotonic,
            valid_until_utc_nanos,
            ..
        } => (
            parent,
            *evaluated_at,
            *valid_until_monotonic,
            *valid_until_utc_nanos,
        ),
        Status::Terminal { .. } | Status::Unavailable { .. } => return status.clone(),
    };
    // The poll can sample its clock before a concurrently acknowledged cut arrives.
    if now.monotonic < started.monotonic {
        return unavailable(Reason::ClockUnavailable);
    }
    let reason = if now.utc < started.utc
        || deadline <= started.monotonic
        || deadline_utc <= started.utc.utc().unix_nanos()
    {
        Some(Reason::ClockUnavailable)
    } else if now.monotonic >= deadline || now.utc.utc().unix_nanos() >= deadline_utc {
        Some(Reason::LeaseElapsed)
    } else {
        None
    };
    if let Some(reason) = reason {
        // A later UTC correction cannot make the same acknowledged cut current again.
        owner.latest = Some(unavailable(reason));
        return unavailable(reason);
    }
    let Some(product) = store.get(&parent.product_id).filter(|product| {
        nowcast.owns(product)
            && product.lifecycle.is_current()
            && product.revision == parent.revision
            && product
                .expiry_utc
                .is_some_and(|at| now.utc.utc() < at.utc())
    }) else {
        return unavailable(Reason::ParentUnavailable);
    };
    let parent_deadline = product.payload["live_timing"]["expiry_monotonic"]
        .as_u64()
        .map(MonotonicTimestamp::from_nanos);
    if !parent_deadline.is_some_and(|parent_deadline| deadline <= parent_deadline)
        || owner.checked_parent.as_ref() != Some(parent)
            && !DirectMotionParent::of(product).is_ok_and(|exact| exact == *parent)
    {
        return unavailable(Reason::ParentUnavailable);
    }
    owner.checked_parent = Some(parent.clone());
    status.clone()
}

#[cfg(test)]
#[path = "regional_decision_peer_tests.rs"]
mod peer_tests;

#[cfg(test)]
mod tests {
    use std::{error::Error, sync::Arc};

    use eew_core::{
        Clock, DecisionBasis, DecisionDraft, DecisionLifecycleCommand, DecisionLifecycleLimits,
        DecisionLifecycleOwner, DecisionPolicyClass,
    };
    use eew_domain::{ContentHash, EvidenceClass, ServerReceiptTimestamp, UtcTimestamp};
    use serde_json::json;
    use sha2::{Digest, Sha256};

    use crate::{
        live_station::nowcast::tests::regional_desktop_motion_fixture,
        site::policy::{HostObservedPolicy, current::regional_publication_channel},
    };

    use super::{Reason, Status, current_status};

    #[test]
    fn assessment_utc_step_retires_the_cut_before_the_grid_or_monotonic_lease()
    -> Result<(), Box<dyn Error>> {
        let (mut service, clock, view) = super::super::tests::fixture()?;
        let (_station, station_view) = tokio::sync::watch::channel(Arc::new(view));
        service.attach_development_live_station(station_view)?;
        let (mut publisher, mut originals) = regional_desktop_motion_fixture(&clock)?;
        for product in &mut originals {
            product.payload["evidence_class"] = json!(EvidenceClass::ComponentOnly);
        }
        let (grid_tx, grid_rx) = publisher.regional_publication_channel()?;
        service.attach_development_regional_nowcast(grid_rx)?;
        let grids = publisher.update(&originals[..2], &clock)?;
        grid_tx.offer_admitted(&publisher, &grids)?;
        assert!(service.drive_lifecycle()?.is_some());
        let grid = grids.first().ok_or("original PGA grid")?;
        let nowcast = service
            .live_station
            .as_ref()
            .and_then(|station| station.regional_nowcast.as_ref())
            .ok_or("direct motion owner")?;
        let initial = clock.now()?;
        let time = "2026-10-11T00:00:00Z";
        let policy = HostObservedPolicy::new(
            &serde_json::to_vec(&json!({
                "site":{"schema_version":eew_protocol::MONITORED_SITE_STATE_SCHEMA,"site_id":"authored.host",
                    "revision":1,"label":"Authored clock step site","latitude_degrees":35.0,"longitude_degrees":-117.0,
                    "horizontal_uncertainty_metres":0.0,"location_source":"manual","acquired_utc":time,"persistence":"session_only",
                    "privacy":"private_local_exact","active":true,"created_utc":time,"updated_utc":time,"local_decision_profile_id":"test.peak"},
                "policy":{"profiles":[{"policy_id":"test.peak","policy_class":"human","measure":"pga","rule":{"kind":"observed_finite_window"},
                    "levels":[{"ordinal":1,"issue_score":0.000001,"retain_score":0.0000008}],"maximum_lease_nanos":100_000_000}]},
                "evidence_class":"component_only"
            }))?,
            initial,
        )?;
        let (_, evaluation) = policy.assess(&grids, initial)?;
        let utc_deadline = evaluation.valid_until_utc_nanos.ok_or("UTC deadline")?;
        let monotonic_deadline = evaluation
            .valid_until_monotonic
            .ok_or("monotonic deadline")?;
        let parent = super::DirectMotionParent::of(grid)?;
        assert_eq!(
            evaluation.parent_payload_sha256,
            Some(parent.payload_sha256)
        );
        assert!(utc_deadline < grid.expiry_utc.ok_or("grid UTC deadline")?.unix_nanos());
        assert!(initial.monotonic < monotonic_deadline);
        let mut decision = DecisionLifecycleOwner::new(
            ContentHash::from_bytes([1; 32]),
            ContentHash::from_bytes([2; 32]),
            EvidenceClass::ComponentOnly,
            DecisionLifecycleLimits::new(1, 1, 1, 0)?,
        );
        let record = decision
            .apply_at(
                DecisionLifecycleCommand::Issue(DecisionDraft {
                    basis: DecisionBasis {
                        policy_sha256: policy.policy_sha256(),
                        evaluation_sha256: ContentHash::from_bytes(
                            Sha256::digest(serde_json::to_vec(&evaluation)?).into(),
                        ),
                        policy_class: DecisionPolicyClass::Human,
                        targets: vec![policy.target()],
                        evidence_refs: vec![parent.payload_sha256],
                        event_refs: Vec::new(),
                    },
                    level: 1,
                    lease: monotonic_deadline.duration_since(initial.monotonic)?,
                }),
                initial,
            )?
            .pop()
            .ok_or("authored issue")?;
        let active = Status::Active {
            record,
            parent,
            cut_sha256: ContentHash::from_bytes([3; 32]),
            valid_until_monotonic: monotonic_deadline,
            valid_until_utc_nanos: utc_deadline,
        };
        let (_decision_tx, mut owner) =
            regional_publication_channel(&policy, &decision, initial.monotonic);
        owner.latest = Some(active.clone());
        assert_eq!(
            current_status(&mut owner, nowcast, &service.store, initial),
            active
        );

        let at_deadline = super::ClockReading {
            utc: ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(utc_deadline)?),
            ..initial
        };
        let elapsed = Status::Unavailable {
            reason: Reason::LeaseElapsed,
        };
        assert_eq!(
            current_status(&mut owner, nowcast, &service.store, at_deadline),
            elapsed
        );
        assert_eq!(
            current_status(&mut owner, nowcast, &service.store, initial),
            elapsed
        );
        Ok(())
    }
}
