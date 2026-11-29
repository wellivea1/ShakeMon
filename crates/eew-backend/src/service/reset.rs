//! Returned-error consistency for reconstructed streams and bundled loading.
use super::site_commands::SiteCommit;
use super::{
    BackendError, BackendMode, BackendService, ClockRunState, Command, CommandOutcome, Delta,
    ErrorCategory, Operation, ProductStore, Recoverability, RevisionJournal, identity,
};

impl BackendService {
    pub(super) fn reject_replay_control(
        &mut self,
        command: &Command,
        error: &BackendError,
        prior: Option<Delta>,
    ) -> CommandOutcome {
        let mut outcome = self.rejection(
            command,
            ErrorCategory::CommandRejected,
            &format!("replay control could not complete: {error}"),
            Recoverability::RetrySameConnection,
        );
        // Elapsed backend progress is an independent preceding cut. Retain it
        // explicitly in the rejected response rather than conceal an advance.
        outcome.snapshot = self.take_execution_snapshot();
        outcome.delta = if outcome.snapshot.is_some() {
            None
        } else {
            prior
        };
        self.remember(command, &outcome);
        outcome
    }

    pub(super) fn reset_stream(&mut self, position_ns: u64) -> Result<(), BackendError> {
        self.reset_stream_cut(position_ns, false)
    }

    pub(super) fn reset_stream_cut(
        &mut self,
        position_ns: u64,
        persist_sites: bool,
    ) -> Result<(), BackendError> {
        self.reset_site_cut(
            position_ns,
            if persist_sites {
                SiteCommit::Persist
            } else {
                SiteCommit::None
            },
        )
    }

    pub(super) fn reset_site_cut(
        &mut self,
        position_ns: u64,
        site_commit: SiteCommit,
    ) -> Result<(), BackendError> {
        let generation = self
            .stream_generation
            .checked_add(1)
            .ok_or(BackendError::StreamEpochExhausted)?;
        let next_epoch = identity(&format!("{}.{}", self.stream_epoch_prefix, generation))?;
        let journal = RevisionJournal::new(
            self.service_instance_id.clone(),
            next_epoch.clone(),
            self.limits.journal_capacity as usize,
        )?;
        let mut next_store = ProductStore::new(journal.clone());
        // First, so a client always knows what the input is before it is told
        // anything derived from it.
        if self.mode != BackendMode::LiveShadow {
            next_store.apply(Operation::Upsert, self.feed.clone())?;
        }
        let target = position_ns.min(self.replay_duration_ns());
        if self.mode == BackendMode::OfflineDemo {
            for scheduled in self.scenario.due_through(target) {
                next_store.apply(scheduled.operation, scheduled.envelope.clone())?;
            }
        } else if self.mode == BackendMode::LiveShadow {
            for (operation, envelope) in self.live_native_rebuild()?.unwrap_or_default() {
                next_store.apply(operation, envelope)?;
            }
        } else {
            for envelope in &self.archive_baseline {
                next_store.apply(Operation::Upsert, envelope.clone())?;
            }
            // Everything the replay had already reached. A rebuilt stream must
            // show the state at this instant, and a detection that had been
            // released is part of it.
            for item in self.detections_through(target) {
                let (operation, envelope) = item?;
                next_store.apply(operation, envelope)?;
            }
        }
        for (operation, envelope) in self.site_projection()? {
            next_store.apply(operation, envelope)?;
        }
        if let Some(regional) = self.regional_retained_products()
            && !regional.is_empty()
        {
            let mut heads = next_store
                .products()
                .into_iter()
                .cloned()
                .collect::<Vec<_>>();
            heads.extend(regional);
            next_store = ProductStore::with_initial_products(journal, heads)?;
        }
        let old_store = std::mem::replace(&mut self.store, next_store);
        let old_policy_epoch =
            std::mem::replace(&mut self.site_policy_epoch, next_epoch.as_str().to_owned());
        let old_epoch = std::mem::replace(&mut self.stream_epoch, next_epoch);
        let old_policy = self.site_policy.take();
        let old_completed = std::mem::take(&mut self.completed);
        let old_lifecycle = self.lifecycle_view_stamp.take();
        let old_decision = self.decision_view_stamp.take();
        let old_context = self.owner_view_context.take();
        let old_scalars = (
            self.stream_generation,
            self.position_ns,
            self.run_state,
            self.message_counter,
            self.pending_resnapshot,
        );
        self.stream_generation = generation;
        self.position_ns = target;
        self.run_state = ClockRunState::Paused;
        self.pending_resnapshot = true;
        let result = (|| {
            let limit = usize::try_from(self.limits.maximum_message_bytes).unwrap_or(usize::MAX);
            let ordinary_bytes =
                self.store
                    .products()
                    .into_iter()
                    .try_fold(8192_usize, |sum, e| {
                        serde_json::to_vec(e)
                            .map(|v| sum.saturating_add(v.len() + 1))
                            .map_err(|e| crate::site::SiteRegistryError::Projection {
                                reason: e.to_string(),
                            })
                    })?;
            let capacity = usize::try_from(self.limits.maximum_snapshot_products)
                .unwrap_or(usize::MAX)
                .saturating_sub(self.store.products().len());
            for (operation, envelope) in self.nominal_site_references(
                limit.saturating_sub(ordinary_bytes).min(limit / 4),
                capacity,
            )? {
                self.store.apply(operation, envelope)?;
            }
            let used = self
                .store
                .products()
                .iter()
                .try_fold(8192_usize, |sum, e| {
                    serde_json::to_vec(e)
                        .map(|b| sum.saturating_add(b.len() + 1))
                        .map_err(|e| crate::site::SiteRegistryError::Projection {
                            reason: e.to_string(),
                        })
                })?;
            for envelope in self.site_policy_products(
                limit.saturating_sub(used).min(limit / 4),
                (self.limits.maximum_snapshot_products as usize)
                    .saturating_sub(self.store.products().len()),
            )? {
                self.store.apply(Operation::Upsert, envelope)?;
            }
            if self.post_event_site_review_ready()
                && self.store.products().len() < self.limits.maximum_snapshot_products as usize
            {
                let used = self
                    .store
                    .products()
                    .iter()
                    .try_fold(8192_usize, |sum, e| {
                        serde_json::to_vec(e)
                            .map(|b| sum.saturating_add(b.len() + 1))
                            .map_err(|e| crate::site::SiteRegistryError::Projection {
                                reason: e.to_string(),
                            })
                    })?;
                if let Some(envelope) =
                    self.post_event_site_review(limit.saturating_sub(used).min(limit / 4))?
                {
                    self.store.apply(Operation::Upsert, envelope)?;
                }
            }
            self.publish_lifecycle_view()?;
            self.validate_snapshot_cut()?;
            self.validate_reconstruction_draft()?;
            let live = self.prepare_live_rebuild()?;
            if site_commit == SiteCommit::Persist {
                self.sites.persist()?;
            }
            // All fallible projection, capacity, reconstruction and live decoding
            // precede persistence. Only infallible adoption follows its success.
            if site_commit != SiteCommit::Preflight {
                self.finish_live_rebuild(live);
            }
            Ok(())
        })();
        if result.is_err() || site_commit == SiteCommit::Preflight {
            self.store = old_store;
            self.stream_epoch = old_epoch;
            self.site_policy_epoch = old_policy_epoch;
            self.site_policy = old_policy;
            self.completed = old_completed;
            self.lifecycle_view_stamp = old_lifecycle;
            self.decision_view_stamp = old_decision;
            self.owner_view_context = old_context;
            (
                self.stream_generation,
                self.position_ns,
                self.run_state,
                self.message_counter,
                self.pending_resnapshot,
            ) = old_scalars;
        }
        result
    }

    pub(super) fn load_bundled_replay(&mut self) -> Result<(), BackendError> {
        let old_session = self.session.take();
        let old_baseline = std::mem::take(&mut self.archive_baseline);
        let old_schedule = std::mem::replace(
            &mut self.archive_detections,
            std::sync::Arc::from(Vec::new()),
        );
        let old_summary = self.detection_summary.take();
        let old_fields = (
            self.mode,
            self.origin,
            self.feed.clone(),
            self.feed_revision,
        );
        self.mode = BackendMode::OfflineDemo;
        self.origin = self.demo_origin;
        let result = self
            .revise_feed(&crate::feed::FeedHealth::bundled())
            .and_then(|()| self.reset_stream(0));
        if result.is_err() {
            self.session = old_session;
            self.archive_baseline = old_baseline;
            self.archive_detections = old_schedule;
            self.detection_summary = old_summary;
            (self.mode, self.origin, self.feed, self.feed_revision) = old_fields;
        }
        result
    }
}
