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
        self.publish_cut(batch.into_iter().map(Ok), false, SiteCommit::None, false)
    }

    pub(super) fn publish_replay(
        &mut self,
        batch: impl IntoIterator<Item = (Operation, ProductEnvelope)>,
    ) -> Result<Option<Delta>, BackendError> {
        self.publish_cut(batch.into_iter().map(Ok), true, SiteCommit::None, false)
    }

    pub(super) fn publish_replay_try(
        &mut self,
        batch: impl IntoIterator<Item = Result<(Operation, ProductEnvelope), BackendError>>,
    ) -> Result<Option<Delta>, BackendError> {
        self.publish_cut(batch, true, SiteCommit::None, false)
    }

    pub(super) fn publish_site_cut(
        &mut self,
        batch: Vec<(Operation, ProductEnvelope)>,
        site_commit: SiteCommit,
    ) -> Result<Option<Delta>, BackendError> {
        self.publish_cut(batch.into_iter().map(Ok), false, site_commit, false)
    }

    pub(super) fn publish_viewport_cut(
        &mut self,
        batch: Vec<(Operation, ProductEnvelope)>,
    ) -> Result<Option<Delta>, BackendError> {
        self.publish_cut(batch.into_iter().map(Ok), false, SiteCommit::None, true)
    }

    fn publish_cut(
        &mut self,
        batch: impl IntoIterator<Item = Result<(Operation, ProductEnvelope), BackendError>>,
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
        let result = self.prepare_publication(batch, replay).and_then(|delta| {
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
        batch: impl IntoIterator<Item = Result<(Operation, ProductEnvelope), BackendError>>,
        replay: bool,
    ) -> Result<Option<Delta>, BackendError> {
        let previous_sequence = self.store.sequence();
        let mut changes = Changes {
            products: Vec::new(),
            bytes: 0,
            snapshot: false,
            replay,
        };
        for item in batch {
            let (operation, product) = item?;
            self.stage_change(&mut changes, operation, product)?;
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
