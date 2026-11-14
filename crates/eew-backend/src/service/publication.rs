//! A bounded prospective product cut, committed only after publication preflight.

use super::site_commands::SiteCommit;
use super::{BackendError, BackendService, ProductStore, lifecycle_view};
use eew_protocol::{Change, DELTA_SCHEMA, Delta, Operation, PROTOCOL_VERSION, ProductEnvelope};

const REPLAY_TRANSITION_BYTES: usize = 64 * 1024 * 1024;
const REPLAY_TRANSITION_MUTATIONS: usize = 100_000;

struct Changes {
    products: Vec<Change>,
    bytes: usize,
    snapshot: bool,
    replay: bool,
}

impl Changes {
    fn add(&mut self, change: Change, service: &BackendService) -> Result<(), BackendError> {
        if self.snapshot {
            return Ok(());
        }
        let size = serde_json::to_vec(&change).map_err(error)?.len();
        let bytes = self
            .bytes
            .checked_add(size + 1)
            .ok_or_else(|| error("change bytes overflow"))?;
        let limit = usize::try_from(service.limits.maximum_message_bytes).unwrap_or(usize::MAX);
        let count_exceeded = self.products.len() >= service.limits.maximum_delta_changes as usize;
        if self.replay && (count_exceeded || bytes.saturating_add(8192) > limit) {
            self.snapshot = true;
            self.products.clear();
            return Ok(());
        }
        if count_exceeded || bytes > limit {
            return Err(error("prospective delta exceeds configured capacity"));
        }
        self.bytes = bytes;
        self.products.push(change);
        Ok(())
    }

    fn budget(&self, store: &ProductStore) -> Result<usize, BackendError> {
        if self.snapshot {
            store
                .products()
                .into_iter()
                .try_fold(8192_usize, |sum, product| {
                    sum.checked_add(serde_json::to_vec(product).map_err(error)?.len() + 1)
                        .ok_or_else(|| error("snapshot bytes overflow"))
                })
        } else {
            Ok(self.bytes.saturating_add(8192))
        }
    }

    fn capacity(&self, service: &BackendService) -> usize {
        if self.snapshot {
            (service.limits.maximum_snapshot_products as usize).saturating_sub(service.store.len())
        } else {
            (service.limits.maximum_delta_changes as usize).saturating_sub(self.products.len())
        }
    }
}

fn error(reason: impl std::fmt::Display) -> BackendError {
    BackendError::Publication {
        reason: reason.to_string(),
    }
}

impl BackendService {
    pub(super) fn publish(
        &mut self,
        batch: Vec<(Operation, ProductEnvelope)>,
    ) -> Result<Option<Delta>, BackendError> {
        self.publish_cut(
            batch.into_iter().map(|(op, p)| Ok((None, op, p))),
            false,
            SiteCommit::None,
            false,
        )
    }

    pub(super) fn publish_replay(
        &mut self,
        batch: impl IntoIterator<Item = (Operation, ProductEnvelope)>,
    ) -> Result<Option<Delta>, BackendError> {
        self.publish_cut(
            batch.into_iter().map(|(op, p)| Ok((None, op, p))),
            true,
            SiteCommit::None,
            false,
        )
    }

    pub(super) fn publish_replay_try(
        &mut self,
        batch: impl IntoIterator<Item = Result<(u64, Operation, ProductEnvelope), BackendError>>,
    ) -> Result<Option<Delta>, BackendError> {
        self.publish_cut(
            batch
                .into_iter()
                .map(|item| item.map(|(at, op, p)| (Some(at), op, p))),
            true,
            SiteCommit::None,
            false,
        )
    }

    pub(super) fn publish_site_cut(
        &mut self,
        batch: Vec<(Operation, ProductEnvelope)>,
        site_commit: SiteCommit,
    ) -> Result<Option<Delta>, BackendError> {
        self.publish_cut(
            batch.into_iter().map(|(op, p)| Ok((None, op, p))),
            false,
            site_commit,
            false,
        )
    }

    pub(super) fn publish_viewport_cut(
        &mut self,
        batch: Vec<(Operation, ProductEnvelope)>,
    ) -> Result<Option<Delta>, BackendError> {
        self.publish_cut(
            batch.into_iter().map(|(op, p)| Ok((None, op, p))),
            false,
            SiteCommit::None,
            true,
        )
    }

    fn publish_cut(
        &mut self,
        batch: impl IntoIterator<Item = Result<(Option<u64>, Operation, ProductEnvelope), BackendError>>,
        replay: bool,
        site_commit: SiteCommit,
        presentation: bool,
    ) -> Result<Option<Delta>, BackendError> {
        let (count, bytes) = if replay {
            (REPLAY_TRANSITION_MUTATIONS, REPLAY_TRANSITION_BYTES)
        } else {
            (
                self.limits.maximum_delta_changes as usize,
                usize::try_from(self.limits.maximum_message_bytes).unwrap_or(usize::MAX),
            )
        };
        self.store.begin_batch(count, bytes)?;
        // Only the optional bounded policy state is copied, never the complete
        // current store or journal. No external effect occurs during preparation.
        let previous_policy = self.site_policy.clone();
        let previous_counter = self.message_counter;
        let previous_snapshot = self.pending_resnapshot;
        let result = self
            .prepare_publication(batch, replay, &previous_policy)
            .and_then(|delta| {
                if presentation {
                    tracing::debug_span!("viewport_complete_state_preflight")
                        .in_scope(|| self.validate_current_state_capacity())?;
                } else {
                    self.validate_current_state_capacity()?;
                }
                self.store.validate_batch_commit()?;
                if site_commit != SiteCommit::None {
                    self.validate_reconstruction_draft()?;
                }
                if site_commit == SiteCommit::Preflight {
                    return Ok(delta);
                }
                if site_commit == SiteCommit::Persist {
                    self.sites.persist()?;
                }
                // No mutation or validation intervenes between preflight and commit.
                // Defend against a future violation after an external write.
                let committed = if presentation {
                    self.store.commit_batch_retiring_history()
                } else {
                    self.store.commit_batch()
                };
                if let Err(error) = committed {
                    if matches!(site_commit, SiteCommit::Persist | SiteCommit::Written) {
                        self.sites.latch_recovery();
                    }
                    return Err(error.into());
                }
                Ok(delta)
            });
        if result.is_err() || site_commit == SiteCommit::Preflight {
            self.store.abort_batch();
            self.site_policy = previous_policy;
            self.message_counter = previous_counter;
            self.pending_resnapshot = previous_snapshot;
        }
        result
    }

    fn stage_change(
        &mut self,
        changes: &mut Changes,
        operation: Operation,
        product: ProductEnvelope,
    ) -> Result<(), BackendError> {
        if matches!(
            self.store.apply(operation, product.clone())?,
            eew_protocol::store::Applied::Recorded(_)
        ) {
            changes.add(Change { operation, product }, self)?;
        }
        Ok(())
    }

    fn prepare_publication(
        &mut self,
        batch: impl IntoIterator<Item = Result<(Option<u64>, Operation, ProductEnvelope), BackendError>>,
        replay: bool,
        previous_policy: &Option<crate::site::policy::Runtime>,
    ) -> Result<Option<Delta>, BackendError> {
        let previous_sequence = self.store.sequence();
        let mut changes = Changes {
            products: Vec::new(),
            bytes: 0,
            snapshot: false,
            replay,
        };
        let mut group = None;
        let mut policy_input = false;
        let mut stepped_policy = false;
        for item in batch {
            let (at, operation, product) = item?;
            if at != group {
                if policy_input {
                    stepped_policy |= self.step_replay_policy(group, &mut changes)?;
                }
                group = at;
                policy_input = false;
            }
            policy_input |= at.is_some()
                && matches!(
                    product.payload_schema_version.as_str(),
                    eew_products::direct_motion::SCHEMA
                        | eew_products::source_prediction::FIELD_SCHEMA
                );
            self.stage_change(&mut changes, operation, product)?;
        }
        if policy_input {
            stepped_policy |= self.step_replay_policy(group, &mut changes)?;
        }
        let limit = usize::try_from(self.limits.maximum_message_bytes).unwrap_or(usize::MAX);
        let ordinary_bytes = if !self.sites.is_empty()
            && (self.clock().data_time_utc.is_some() || self.live_station.is_some())
        {
            changes.budget(&self.store)?
        } else {
            0
        };
        for (operation, product) in self.nominal_site_references(
            limit.saturating_sub(ordinary_bytes).min(limit / 4),
            changes.capacity(self),
        )? {
            self.stage_change(&mut changes, operation, product)?;
        }
        let used = changes.budget(&self.store)?;
        for product in self.site_policy_products(
            limit.saturating_sub(used).min(limit / 4),
            changes.capacity(self),
        )? {
            self.stage_change(&mut changes, Operation::Upsert, product)?;
        }
        // Intermediate owner work is provisional too. A refused final preview
        // must not silently adopt it behind the last published checkpoint.
        if stepped_policy
            && self
                .site_policy
                .as_ref()
                .and_then(|r| r.recorded_context())
                .is_none_or(|c| c.preview.evaluated_replay_nanos != self.position_ns)
        {
            self.site_policy.clone_from(previous_policy);
        }
        if self.post_event_site_review_ready() && changes.capacity(self) > 0 {
            let used = changes.budget(&self.store)?;
            if let Some(product) =
                self.post_event_site_review(limit.saturating_sub(used).min(limit / 4))?
            {
                self.stage_change(&mut changes, Operation::Upsert, product)?;
            }
        }
        if self.store.len() > self.limits.maximum_snapshot_products as usize {
            return Err(error("prospective product count exceeds snapshot capacity"));
        }
        if changes.snapshot {
            return self.prepare_replay_snapshot();
        }
        if changes.products.is_empty() {
            return Ok(None);
        }
        let delta = Delta {
            schema_version: DELTA_SCHEMA.to_owned(),
            protocol_version: PROTOCOL_VERSION.to_owned(),
            message_id: self.next_message_id("delta"),
            generated_utc: self.origin,
            backend_publication: None,
            service_instance_id: self.service_instance_id.clone(),
            stream_epoch: self.stream_epoch.clone(),
            previous_sequence,
            sequence: self.store.sequence(),
            clock: self.clock(),
            coalesced: false,
            coalesced_from_sequence: None,
            changes: changes.products,
        };
        if let Err(error) = self.validate_delta_cut(&delta) {
            if replay {
                return self.prepare_replay_snapshot();
            }
            return Err(error);
        }
        Ok(Some(delta))
    }

    fn step_replay_policy(
        &mut self,
        at: Option<u64>,
        changes: &mut Changes,
    ) -> Result<bool, BackendError> {
        let Some(at) = at.filter(|at| *at < self.position_ns) else {
            return Ok(false);
        };
        if self.sites.is_empty() || !self.ensure_site_policy_owner()? {
            return Ok(false);
        }
        let utc = i64::try_from(at)
            .ok()
            .and_then(|at| self.origin.unix_nanos().checked_add(at))
            .and_then(|utc| eew_domain::UtcTimestamp::from_unix_nanos(utc).ok())
            .ok_or_else(|| error("intermediate replay policy clock overflow"))?;
        let now = eew_protocol::ProtocolTimestamp::from_utc(utc);
        let limit = usize::try_from(self.limits.maximum_message_bytes).unwrap_or(usize::MAX);
        // Stage real reference revisions in the existing transaction. A private
        // evaluation must never reuse an id/revision with a different body.
        for (operation, product) in crate::site::motion::products(
            &self.store,
            &self.sites.sites(),
            &self.producer,
            now,
            at,
            limit / 4,
            self.motion_envelope_config(),
        )? {
            self.stage_change(changes, operation, product)?;
        }
        let runtime = self
            .site_policy
            .as_mut()
            .ok_or_else(|| error("policy owner missing"))?;
        if runtime
            .step(&self.store, &self.sites.sites(), now, at)?
            .is_none()
        {
            return Err(error("intermediate replay policy exceeds episode capacity"));
        }
        Ok(true)
    }

    fn validate_current_state_capacity(&mut self) -> Result<(), BackendError> {
        // A connected client's small deltas must never accumulate a state that
        // cannot be recovered after reconnect. Reuse exact prospective envelope
        // accounting for every publication, not just presentation products.
        let bytes = self
            .store
            .encoded_product_bytes()
            .checked_add(self.store.len())
            .and_then(|bytes| {
                bytes.checked_add(8192_usize + lifecycle_view::PUBLICATION_RESERVE_BYTES)
            })
            .ok_or_else(|| error("complete snapshot capacity count overflow"))?;
        if bytes as u64 > self.limits.maximum_message_bytes {
            // Near the bound, check the actual snapshot before refusing a state
            // that fits. Ordinary ticks do not copy or re-encode all products.
            self.validate_snapshot_cut()?;
        }
        Ok(())
    }

    pub(super) fn validate_delta_cut(&self, delta: &Delta) -> Result<(), BackendError> {
        delta
            .validate_publication_draft(self.limits)
            .map_err(error)?;
        let size = serde_json::to_vec(delta).map_err(error)?.len();
        if size
            .checked_add(lifecycle_view::PUBLICATION_RESERVE_BYTES)
            .is_none_or(|size| size as u64 > self.limits.maximum_message_bytes)
        {
            return Err(error(
                "prospective delta exceeds message capacity with publication reserve",
            ));
        }
        Ok(())
    }

    fn prepare_replay_snapshot(&mut self) -> Result<Option<Delta>, BackendError> {
        self.validate_snapshot_cut()?;
        self.pending_resnapshot = true;
        Ok(None)
    }

    pub(super) fn validate_snapshot_cut(&mut self) -> Result<(), BackendError> {
        // Copy a complete snapshot only for an oversized cut, never every tick.
        // It retains the stream epoch and native sequence, with explicit complete
        // state rather than silently dropping/coalescing intermediate mutations.
        let snapshot = self.snapshot();
        snapshot
            .validate_publication_draft(self.limits)
            .map_err(error)?;
        let size = serde_json::to_vec(&snapshot).map_err(error)?.len();
        if size
            .checked_add(lifecycle_view::PUBLICATION_RESERVE_BYTES)
            .is_none_or(|size| size as u64 > self.limits.maximum_message_bytes)
        {
            return Err(error(
                "prospective snapshot exceeds message capacity with publication reserve",
            ));
        }
        Ok(())
    }

    pub(crate) fn take_execution_snapshot(&mut self) -> Option<eew_protocol::Snapshot> {
        std::mem::take(&mut self.pending_resnapshot).then(|| self.snapshot())
    }
}
