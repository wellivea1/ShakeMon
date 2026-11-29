//! Recompute original inputs before adopting any persisted replay products.
use super::{
    BackendError, BackendMode, BackendService, ClockRunState, Operation, PreparedReplay,
    ProductStore, ProtocolTimestamp, Rate, Revision, RevisionJournal, Sequence, identity,
};
use crate::{
    reconstruction::{
        QUALIFICATION as FILE_QUALIFICATION, ReconstructionCheckpoint, ReconstructionFile,
        RecordedReplay, SCHEMA,
    },
    site::policy::{EVALUATIONS_SCHEMA, EvaluationHistory},
};
use eew_products::{motion_envelope, site_arrival, site_motion};
use eew_protocol::ProductEnvelope;
use sha2::{Digest, Sha256};
use std::sync::Arc;

impl BackendService {
    pub(super) fn validate_reconstruction_draft(&mut self) -> Result<(), BackendError> {
        if let (Some(file), Some(checkpoint)) = (
            self.reconstruction_file(),
            self.reconstruction_checkpoint()?,
        ) {
            let bytes =
                serde_json::to_vec(&checkpoint).map_err(|error| failure(&error.to_string()))?;
            ReconstructionCheckpoint::decode(&bytes, file.software())
                .map_err(|error| failure(&error.to_string()))?;
        }
        Ok(())
    }

    pub fn attach_reconstruction_file(
        &mut self,
        file: Arc<ReconstructionFile>,
        checkpoint: Option<ReconstructionCheckpoint>,
    ) -> Result<(), BackendError> {
        if !self.sites.persistence_configured() || self.sites.session_only_count() != 0 {
            return Err(failure(
                "reconstruction requires an explicit persistent private-site registry",
            ));
        }
        if self.lifecycle.is_some() || self.decisions.is_some() || self.live_station.is_some() {
            return Err(failure(
                "development replay reconstruction excludes live station and host-clock ledger authorities",
            ));
        }
        if let Some(checkpoint) = checkpoint {
            if checkpoint.software_sha256 != file.software()
                || checkpoint.schema_version != SCHEMA
                || checkpoint.qualification != FILE_QUALIFICATION
            {
                return Err(failure("reconstruction header or software mismatch"));
            }
            if let Some(replay) = checkpoint.replay {
                self.restore_replay(&replay)?;
            }
        }
        self.reconstruction_file = Some(file);
        Ok(())
    }

    #[must_use]
    pub fn reconstruction_file(&self) -> Option<Arc<ReconstructionFile>> {
        self.reconstruction_file.as_ref().map(Arc::clone)
    }

    /// A bounded private state record, not a wire publication or historical
    /// journal. Original product envelopes are retained without re-authoring.
    pub fn reconstruction_checkpoint(
        &mut self,
    ) -> Result<Option<ReconstructionCheckpoint>, BackendError> {
        let Some(file) = self.reconstruction_file() else {
            return Ok(None);
        };
        self.sites.require_ready()?;
        let replay = if self.mode == BackendMode::ArchiveReplay {
            if self.sites.session_only_count() != 0 {
                return Err(failure("reconstruction cannot persist session-only sites"));
            }
            let session = self
                .session
                .as_ref()
                .ok_or_else(|| failure("reconstruction session missing"))?;
            let (descriptor, descriptor_sha256) = session
                .verified
                .descriptor_origin()
                .ok_or_else(|| failure("reconstruction requires original descriptor bytes"))?;
            file.exclude_inputs(
                std::iter::once(descriptor).chain(
                    session
                        .verified
                        .files()
                        .iter()
                        .map(|f| f.reference.path.as_path()),
                ),
            )
            .map_err(storage_failure)?;
            let descriptor_path = descriptor.to_owned();
            if !descriptor_path.is_absolute() {
                return Err(failure(
                    "development replay reconstruction requires an absolute descriptor path",
                ));
            }
            let sites = self.sites.sites().into_iter().cloned().collect();
            let mut snapshot = self.snapshot();
            snapshot.message_id = identity("message.replay-reconstruction")?;
            snapshot.sequence = Sequence::ORIGIN;
            snapshot.earliest_journal_sequence_available = Sequence::ORIGIN;
            snapshot.clock.state = ClockRunState::Paused;
            snapshot.products.retain(retained);
            snapshot
                .validate_publication_draft(self.limits)
                .map_err(|_| failure("reconstruction snapshot invalid"))?;
            Some(RecordedReplay {
                descriptor_path,
                descriptor_sha256,
                policy_epoch: self.site_policy_epoch.clone(),
                policy_context: self
                    .site_policy
                    .as_ref()
                    .and_then(|p| p.recorded_context())
                    .cloned(),
                sites,
                snapshot,
            })
        } else {
            None
        };
        Ok(Some(ReconstructionCheckpoint {
            schema_version: SCHEMA.to_owned(),
            software_sha256: file.software(),
            replay,
            qualification: FILE_QUALIFICATION.to_owned(),
        }))
    }

    fn base_at(&self, position: u64) -> Result<ProductStore, BackendError> {
        if position > self.position_ns {
            return Err(failure("reconstruction input is future-dated"));
        }
        let mut store = ProductStore::new(RevisionJournal::new(
            self.service_instance_id.clone(),
            self.stream_epoch.clone(),
            self.limits.journal_capacity as usize,
        )?);
        for e in &self.archive_baseline {
            store.apply(Operation::Upsert, e.clone())?;
        }
        for item in self.detections_through(position) {
            let (operation, e) = item?;
            store.apply(operation, e)?;
        }
        Ok(store)
    }
    fn validate_point(
        &self,
        original: &ProductEnvelope,
        sites: &[eew_protocol::MonitoredSite],
    ) -> Result<(), BackendError> {
        let point: site_motion::NominalSiteMotion =
            serde_json::from_value(original.payload.clone())
                .map_err(|_| failure("reconstruction point invalid"))?;
        point
            .validate()
            .map_err(|_| failure("reconstruction point invalid"))?;
        let site = sites
            .iter()
            .find(|s| {
                s.site_id.as_str() == point.site_id && s.revision.get() == point.site_revision
            })
            .ok_or_else(|| failure("reconstruction point site binding missing"))?;
        site.validate()
            .map_err(|_| failure("reconstruction site invalid"))?;
        let store = self.base_at(point.evaluated_replay_nanos)?;
        let now = self.reconstruction_time(point.evaluated_replay_nanos)?;
        let outputs = crate::site::motion::products(
            &store,
            &[site],
            &self.producer,
            now,
            point.evaluated_replay_nanos,
            usize::MAX,
            None,
        )?;
        let rebuilt = outputs
            .iter()
            .find(|(_, p)| p.product_id == original.product_id)
            .ok_or_else(|| failure("reconstruction point missing"))?;
        let mut rebuilt = rebuilt.1.clone();
        // A bounded publication refusal contains no numerical values. Retain
        // that refusal while checking its site, parent count and provenance;
        // the historical available-byte budget is not reconstructed.
        if point.state == site_motion::ReferenceState::MessageBudgetExceeded {
            let mut payload: site_motion::NominalSiteMotion =
                serde_json::from_value(rebuilt.payload).map_err(|_| failure("point invalid"))?;
            payload.state = point.state;
            payload.tracks.clear();
            payload
                .validate()
                .map_err(|_| failure("point refusal invalid"))?;
            rebuilt.payload = serde_json::to_value(payload)
                .map_err(|_| failure("point refusal encoding invalid"))?;
        }
        if normalized(&rebuilt)? != normalized(original)? {
            return Err(failure("reconstructed nominal point values differ"));
        }
        Ok(())
    }

    fn validate_arrival_reference(
        &self,
        original: &ProductEnvelope,
        sites: &[eew_protocol::MonitoredSite],
    ) -> Result<(), BackendError> {
        let point: site_arrival::NominalSiteArrivals =
            serde_json::from_value(original.payload.clone())
                .map_err(|_| failure("reconstruction arrival reference invalid"))?;
        point
            .validate()
            .map_err(|_| failure("reconstruction arrival reference invalid"))?;
        let site = sites
            .iter()
            .find(|s| {
                s.site_id.as_str() == point.site_id && s.revision.get() == point.site_revision
            })
            .ok_or_else(|| failure("reconstruction arrival site binding missing"))?;
        let site_arrival::SiteReferenceClock::Replay {
            evaluated_replay_nanos,
            ..
        } = point.clock
        else {
            return Err(failure("live arrival reconstruction authority absent"));
        };
        if evaluated_replay_nanos > self.position_ns {
            return Err(failure("reconstruction arrival reference future-dated"));
        }
        let store = self.base_at(evaluated_replay_nanos)?;
        let now = self.reconstruction_time(evaluated_replay_nanos)?;
        let descriptor = self
            .session
            .as_ref()
            .ok_or_else(|| failure("arrival reference session absent"))?
            .verified
            .descriptor();
        let config = descriptor
            .source_development
            .as_ref()
            .or_else(|| {
                descriptor
                    .system_source_development
                    .as_ref()
                    .map(|s| &s.source)
            })
            .ok_or_else(|| failure("arrival reference configuration absent"))?;
        let outputs = crate::site::arrival::products(
            &store,
            &[site],
            &self.producer,
            &crate::site::arrival::Context {
                config,
                system_config: descriptor.source_development.as_ref().and_then(|_| {
                    descriptor
                        .system_source_development
                        .as_ref()
                        .map(|s| &s.source)
                }),
                mode: crate::site::arrival::Mode::Replay {
                    now,
                    position: evaluated_replay_nanos,
                    session_start: eew_domain::UtcTimestamp::from_unix_nanos(
                        descriptor.start_unix_nanos,
                    )
                    .map_err(|_| failure("arrival source epoch invalid"))?,
                },
            },
            usize::MAX,
        )?;
        let mut rebuilt = outputs
            .into_iter()
            .find(|p| p.product_id == original.product_id)
            .ok_or_else(|| failure("reconstruction arrival reference missing"))?;
        if point.state == site_arrival::ArrivalReferenceState::MessageBudgetExceeded {
            let mut payload: site_arrival::NominalSiteArrivals =
                serde_json::from_value(rebuilt.payload)
                    .map_err(|_| failure("arrival refusal invalid"))?;
            payload.state = point.state;
            payload.sources.clear();
            payload
                .validate()
                .map_err(|_| failure("arrival refusal invalid"))?;
            rebuilt.payload =
                serde_json::to_value(payload).map_err(|_| failure("arrival refusal encoding"))?;
        }
        if normalized(&rebuilt)? != normalized(original)? {
            return Err(failure("reconstructed nominal arrival values differ"));
        }
        Ok(())
    }

    fn reconstruction_time(&self, position: u64) -> Result<ProtocolTimestamp, BackendError> {
        self.origin
            .unix_nanos()
            .checked_add(
                i64::try_from(position).map_err(|_| failure("reconstruction clock overflow"))?,
            )
            .and_then(|n| eew_domain::UtcTimestamp::from_unix_nanos(n).ok())
            .map(ProtocolTimestamp::from_utc)
            .ok_or_else(|| failure("reconstruction modeled clock invalid"))
    }
    fn validate_policy_context(
        &self,
        context: &crate::site::policy::PolicyReconstructionContext,
    ) -> Result<(), BackendError> {
        if context.sites.len() > self.limits.maximum_monitored_sites as usize
            || context.parents.len() > 128
            || context.references.len() > 128
        {
            return Err(failure("reconstruction policy context exceeds bounds"));
        }
        let preview = &context.preview;
        preview
            .recorded_owner()?
            .ok_or_else(|| failure("reconstruction policy context refused"))?;
        let mut store = self.base_at(preview.evaluated_replay_nanos)?;
        for parent in &context.parents {
            if store.get(&parent.product_id) != Some(parent) {
                return Err(failure("reconstructed policy parent differs"));
            }
        }
        for reference in &context.references {
            self.validate_point(reference, &context.sites)?;
            store.apply(Operation::Upsert, reference.clone())?;
        }
        let config = self
            .site_policy_config()
            .cloned()
            .ok_or_else(|| failure("reconstruction policy missing"))?;
        let mut runtime =
            crate::site::policy::Runtime::restore(config, &self.site_policy_epoch, preview)?;
        let now = ProtocolTimestamp::from_utc(
            eew_domain::UtcTimestamp::from_unix_nanos(preview.evaluated_unix_nanos)
                .map_err(|_| failure("reconstruction policy clock invalid"))?,
        );
        let product = crate::site::policy::reconstruction_output(
            &self.producer,
            now,
            Revision::new(preview.revision)
                .map_err(|_| failure("reconstruction revision invalid"))?,
            preview,
        )?;
        store.apply(Operation::Upsert, product)?;
        if runtime
            .product(
                &store,
                &context.sites.iter().collect::<Vec<_>>(),
                &self.producer,
                now,
                preview.evaluated_replay_nanos,
                usize::try_from(self.limits.maximum_message_bytes).unwrap_or(usize::MAX),
            )?
            .is_some()
        {
            return Err(failure("reconstructed recorded policy values differ"));
        }
        Ok(())
    }

    fn restore_replay(&mut self, replay: &RecordedReplay) -> Result<(), BackendError> {
        if self.session.is_some()
            || self.mode != BackendMode::OfflineDemo
            || replay.snapshot.mode != BackendMode::ArchiveReplay
            || replay.snapshot.backend_publication.is_some()
            || replay.snapshot.clock.state != ClockRunState::Paused
            || replay.snapshot.sequence != Sequence::ORIGIN
            || replay.snapshot.earliest_journal_sequence_available != Sequence::ORIGIN
            || !replay.descriptor_path.is_absolute()
            || replay.policy_epoch.is_empty()
            || replay.policy_epoch.len() > 160
            || self.sites.sites().into_iter().cloned().collect::<Vec<_>>() != replay.sites
            || replay.snapshot.products.iter().any(|p| !retained(p))
        {
            return Err(failure("reconstruction mode, sites or scope mismatch"));
        }
        replay
            .snapshot
            .validate_publication_draft(self.limits)
            .map_err(|_| failure("reconstruction snapshot invalid"))?;
        let position = replay
            .snapshot
            .clock
            .replay_position_ns
            .ok_or_else(|| failure("reconstruction cursor missing"))?;
        // Check the recorded products' own bindings before reopening original
        // input. Surviving products must still match the regenerated science.
        let maxima = recorded_maxima(replay, position)?;
        let evaluations = recorded_evaluations(replay)?;
        let mut candidate = Self::new_with_site_registry_and_publication_clock(
            self.service_instance_id.as_str(),
            &self.stream_epoch_prefix,
            self.producer.clone(),
            self.demo_origin,
            self.limits,
            self.sites.clone(),
            Arc::clone(&self.publication_clock),
        )?;
        let prepared = PreparedReplay::prepare_for_reconstruction(
            &self.producer,
            &replay.descriptor_path,
            &replay.snapshot.products,
        )
        .map_err(|_| failure("reconstruction input verification failed"))?;
        candidate
            .activate_prepared_replay(prepared)
            .map_err(|_| failure("reconstruction input verification failed"))?;
        let origin = candidate
            .session
            .as_ref()
            .and_then(|s| s.verified.descriptor_origin())
            .ok_or_else(|| failure("reconstruction descriptor identity missing"))?;
        if origin.1 != replay.descriptor_sha256 || position > candidate.replay_duration_ns() {
            return Err(failure(
                "reconstruction descriptor identity or cursor mismatch",
            ));
        }
        candidate.seek_to(position)?;
        if candidate.clock().data_time_utc != replay.snapshot.clock.data_time_utc {
            return Err(failure("reconstruction scientific clock mismatch"));
        }
        let original_base: Vec<_> = replay
            .snapshot
            .products
            .iter()
            .filter(|p| base(p))
            .cloned()
            .collect();
        let rebuilt_base: Vec<_> = candidate
            .store
            .products()
            .into_iter()
            .filter(|p| base(p))
            .cloned()
            .collect();
        if original_base != rebuilt_base {
            return Err(failure("reconstructed original scientific products differ"));
        }
        let feed = candidate.feed.clone();
        let mut products = original_base;
        products.push(feed);
        candidate.store = initial_store(&candidate, products)?;

        // Validate point values with original parents, then retain their exact
        // revisions so maximum and policy reference hashes keep their meaning.
        // Validate stale references at their own modeled boundary under pressure.
        for original in replay
            .snapshot
            .products
            .iter()
            .filter(|p| p.payload_schema_version == site_motion::SCHEMA)
        {
            let point: site_motion::NominalSiteMotion =
                serde_json::from_value(original.payload.clone())
                    .map_err(|_| failure("reconstruction point invalid"))?;
            let sites = if replay.sites.iter().any(|s| {
                s.site_id.as_str() == point.site_id && s.revision.get() == point.site_revision
            }) {
                &replay.sites
            } else {
                &replay
                    .policy_context
                    .as_ref()
                    .ok_or_else(|| failure("reconstruction point site context missing"))?
                    .sites
            };
            candidate.validate_point(original, sites)?;
            candidate.store.apply(Operation::Upsert, original.clone())?;
        }
        for original in replay
            .snapshot
            .products
            .iter()
            .filter(|p| p.payload_schema_version == site_arrival::SCHEMA)
        {
            let point: site_arrival::NominalSiteArrivals =
                serde_json::from_value(original.payload.clone())
                    .map_err(|_| failure("arrival reference invalid"))?;
            let sites = if replay.sites.iter().any(|s| {
                s.site_id.as_str() == point.site_id && s.revision.get() == point.site_revision
            }) {
                &replay.sites
            } else {
                &replay
                    .policy_context
                    .as_ref()
                    .ok_or_else(|| failure("arrival site context absent"))?
                    .sites
            };
            candidate.validate_arrival_reference(original, sites)?;
            candidate.store.apply(Operation::Upsert, original.clone())?;
        }
        for RecordedMaximum {
            original,
            maximum,
            reference,
        } in maxima
        {
            let mut store = candidate.base_at(maximum.evaluated_replay_nanos)?;
            store.apply(Operation::Upsert, reference.clone())?;
            let now = candidate.reconstruction_time(maximum.evaluated_replay_nanos)?;
            let mut computed = crate::site::motion::reconstructed_maximum(
                &store,
                reference,
                candidate
                    .motion_envelope_config()
                    .ok_or_else(|| failure("reconstruction maximum configuration missing"))?,
                now,
                maximum.evaluated_replay_nanos,
            )?
            .ok_or_else(|| failure("reconstruction maximum missing"))?;
            // Preserve value-free pressure/staleness refusals. Their identity
            // and reference bindings are checked; admission at the original
            // byte budget or a later cursor is not claimed by recovery.
            if matches!(
                maximum.state,
                motion_envelope::EnvelopeState::MessageBudgetExceeded
                    | motion_envelope::EnvelopeState::ReferenceUnavailable
            ) {
                let mut payload: motion_envelope::NominalMotionEnvelope =
                    serde_json::from_value(computed.payload)
                        .map_err(|_| failure("reconstruction maximum invalid"))?;
                payload.state = maximum.state;
                payload.pairs.clear();
                payload
                    .validate()
                    .map_err(|_| failure("maximum refusal invalid"))?;
                computed.payload = serde_json::to_value(payload)
                    .map_err(|_| failure("maximum refusal encoding invalid"))?;
            }
            if normalized(&computed)? != normalized(original)? {
                return Err(failure("reconstructed submitted maximum differs"));
            }
            candidate.store.apply(Operation::Upsert, original.clone())?;
        }
        candidate.site_policy_epoch = replay.policy_epoch.clone();
        if let Some(context) = &replay.policy_context {
            candidate.validate_policy_context(context)?;
            let config = candidate
                .site_policy_config()
                .cloned()
                .ok_or_else(|| failure("reconstruction policy configuration missing"))?;
            let mut runtime = crate::site::policy::Runtime::restore(
                config,
                &replay.policy_epoch,
                &context.preview,
            )?;
            if let Some((original, history)) = evaluations {
                runtime.restore_evaluations(&history, &context.preview)?;
                candidate.store.apply(Operation::Upsert, original.clone())?;
            }
            runtime.retain_recorded_context(context.clone());
            candidate.site_policy = Some(runtime);
        } else if let Some(config) = candidate.site_policy_config().cloned() {
            let evidence = candidate
                .session
                .as_ref()
                .ok_or_else(|| failure("reconstruction session missing"))?
                .verified
                .descriptor()
                .evidence_class
                .clone();
            let evidence = serde_json::from_value(serde_json::Value::String(evidence))
                .map_err(|_| failure("reconstruction evidence invalid"))?;
            candidate.site_policy = Some(crate::site::policy::Runtime::new(
                config,
                &replay.policy_epoch,
                evidence,
            )?);
        }
        let recorded: Vec<_> = replay
            .snapshot
            .products
            .iter()
            .filter(|p| p.payload_schema_version == crate::site::policy::PREVIEW_SCHEMA)
            .collect();
        if recorded.len() > 1 {
            return Err(failure("reconstruction repeats policy owner"));
        }
        if let Some(original) = recorded.first() {
            let preview: crate::site::policy::PolicyPreview =
                serde_json::from_value(original.payload.clone())
                    .map_err(|_| failure("reconstruction policy payload invalid"))?;
            preview.recorded_owner()?;
            if preview.scope == crate::site::policy::PreviewScope::Evaluated {
                let context = replay
                    .policy_context
                    .as_ref()
                    .ok_or_else(|| failure("reconstruction evaluated policy context missing"))?;
                if serde_json::to_value(&context.preview)
                    .map_err(|_| failure("reconstruction policy encoding invalid"))?
                    != original.payload
                {
                    return Err(failure("reconstruction visible and recorded policy differ"));
                }
            }
            candidate
                .store
                .apply(Operation::Upsert, (*original).clone())?;
            if preview.evaluated_replay_nanos > position {
                return Err(failure("reconstruction policy view is future-dated"));
            }
            if preview.scope == crate::site::policy::PreviewScope::Evaluated
                && preview.evaluated_replay_nanos == position
                && let Some(regenerated) = candidate.site_policy_product(
                    usize::try_from(self.limits.maximum_message_bytes).unwrap_or(usize::MAX),
                )?
            {
                let fields = original
                    .payload
                    .as_object()
                    .ok_or_else(|| failure("reconstruction policy object invalid"))?
                    .iter()
                    .filter(|(key, value)| regenerated.payload.get(*key) != Some(*value))
                    .map(|(key, _)| key.as_str())
                    .collect::<Vec<_>>()
                    .join(",");
                return Err(failure(&format!(
                    "reconstructed policy differs in fields: {fields}"
                )));
            }
        } else if candidate.site_policy_config().is_some() {
            return Err(failure("reconstruction configured policy view missing"));
        }
        for original in replay
            .snapshot
            .products
            .iter()
            .filter(|p| p.payload_schema_version == crate::site::review::SCHEMA)
        {
            let review = crate::site::review::Review::from_envelope(original)?;
            if candidate
                .clock()
                .data_time_utc
                .is_none_or(|t| t.unix_nanos() < review.available_at_unix_nanos)
            {
                return Err(failure("reconstruction review is future-dated"));
            }
            if review.sites.iter().any(|s| {
                !replay
                    .sites
                    .iter()
                    .any(|current| current.site_id == s.site.site_id)
            }) {
                return Err(failure(
                    "reconstruction review contains an absent private site",
                ));
            }
            let descriptor = candidate
                .session
                .as_ref()
                .ok_or_else(|| failure("review session missing"))?
                .verified
                .descriptor();
            if !descriptor
                .station_motion_development
                .as_ref()
                .is_some_and(|c| c.post_event_review_development)
            {
                return Err(failure("reconstruction review is not enabled"));
            }
            let regenerated = crate::site::review::product(
                &descriptor.session_id,
                serde_json::from_value(serde_json::Value::String(
                    descriptor.evidence_class.clone(),
                ))
                .map_err(|_| failure("review evidence class invalid"))?,
                descriptor.start_unix_nanos,
                descriptor.end_exclusive_unix_nanos,
                &crate::replay_schedule::site_review_products(&candidate.archive_detections)?,
                &review.sites.iter().map(|s| &s.site).collect::<Vec<_>>(),
                review.original_policy.clone(),
                &candidate.producer,
                original.created_utc,
                usize::MAX,
            )?
            .ok_or_else(|| failure("review is unavailable at its original cut"))?;
            if regenerated != *original {
                return Err(failure("reconstructed site review differs"));
            }
            candidate.store.apply(Operation::Upsert, original.clone())?;
        }
        let restored: Vec<_> = candidate
            .store
            .products()
            .into_iter()
            .filter(|p| retained(p))
            .cloned()
            .collect();
        if restored != replay.snapshot.products {
            return Err(failure("reconstruction product set differs"));
        }
        // Validation used temporary mutations. Bootstrap the final current
        // state at origin, without presenting those checks as journal history.
        let products = candidate.store.products().into_iter().cloned().collect();
        candidate.store = initial_store(&candidate, products)?;
        candidate.rate = Rate::new(
            replay.snapshot.clock.rate.numerator,
            replay.snapshot.clock.rate.denominator,
        )
        .map_err(|_| failure("reconstruction replay rate invalid"))?;
        candidate.run_state = ClockRunState::Paused;
        // Restored original policy/history bodies can exceed the fresh seek's
        // evaluated cut. Admit the final recovery state before taking ownership.
        candidate.validate_snapshot_cut()?;
        candidate.lifecycle = self.lifecycle.take();
        candidate.decisions = self.decisions.take();
        candidate.reconstruction_file = self.reconstruction_file.take();
        *self = candidate;
        Ok(())
    }
}

struct RecordedMaximum<'a> {
    original: &'a ProductEnvelope,
    maximum: motion_envelope::NominalMotionEnvelope,
    reference: &'a ProductEnvelope,
}

fn recorded_maxima(
    replay: &RecordedReplay,
    position: u64,
) -> Result<Vec<RecordedMaximum<'_>>, BackendError> {
    let products = &replay.snapshot.products;
    products
        .iter()
        .filter(|p| p.payload_schema_version == motion_envelope::SCHEMA)
        .map(|original| {
            let maximum: motion_envelope::NominalMotionEnvelope =
                serde_json::from_value(original.payload.clone())
                    .map_err(|_| failure("reconstruction maximum invalid"))?;
            maximum
                .validate()
                .map_err(|_| failure("reconstruction maximum invalid"))?;
            if maximum.evaluated_replay_nanos > position {
                return Err(failure("reconstruction maximum is future-dated"));
            }
            let reference = products
                .iter()
                .find(|p| {
                    p.product_id.as_str() == maximum.reference_product_id
                        && p.revision.get() == maximum.reference_revision
                        && p.payload_schema_version == site_motion::SCHEMA
                })
                .ok_or_else(|| failure("reconstruction maximum original reference missing"))?;
            let payload = serde_json::to_vec(&reference.payload)
                .map_err(|_| failure("reconstruction maximum reference encoding failed"))?;
            if maximum.reference_payload_sha256 != format!("{:x}", Sha256::digest(payload)) {
                return Err(failure("reconstruction maximum reference payload differs"));
            }
            Ok(RecordedMaximum {
                original,
                maximum,
                reference,
            })
        })
        .collect()
}

fn recorded_evaluations(
    replay: &RecordedReplay,
) -> Result<Option<(&ProductEnvelope, EvaluationHistory)>, BackendError> {
    let mut evaluations = replay
        .snapshot
        .products
        .iter()
        .filter(|p| p.payload_schema_version == EVALUATIONS_SCHEMA);
    let Some(original) = evaluations.next() else {
        return Ok(None);
    };
    if evaluations.next().is_some() {
        return Err(failure("reconstruction repeats evaluation custody"));
    }
    let context = replay
        .policy_context
        .as_ref()
        .ok_or_else(|| failure("reconstruction evaluation custody lacks original context"))?;
    Ok(Some((
        original,
        EvaluationHistory::from_envelope(original, &context.preview)?,
    )))
}

fn initial_store(
    service: &BackendService,
    products: Vec<ProductEnvelope>,
) -> Result<ProductStore, BackendError> {
    Ok(ProductStore::with_initial_products(
        RevisionJournal::new(
            service.service_instance_id.clone(),
            service.stream_epoch.clone(),
            service.limits.journal_capacity as usize,
        )?,
        products,
    )?)
}
fn retained(product: &ProductEnvelope) -> bool {
    !matches!(
        product.product_kind,
        eew_protocol::ProductKind::ServiceHealth
            | eew_protocol::ProductKind::FeedHealth
            | eew_protocol::ProductKind::WaveformViewport
            | eew_protocol::ProductKind::DiagnosticEvent
    ) && product.payload_schema_version != crate::lifecycle::LIFECYCLE_VIEW_SCHEMA
        && product.payload_schema_version != crate::decision::DECISION_VIEW_SCHEMA
}
fn base(product: &ProductEnvelope) -> bool {
    retained(product)
        && !matches!(
            product.payload_schema_version.as_str(),
            site_motion::SCHEMA
                | site_arrival::SCHEMA
                | motion_envelope::SCHEMA
                | crate::site::policy::PREVIEW_SCHEMA
                | crate::site::policy::EVALUATIONS_SCHEMA
                | crate::site::review::SCHEMA
        )
}
fn normalized(product: &ProductEnvelope) -> Result<serde_json::Value, BackendError> {
    let mut value = serde_json::to_value(product)
        .map_err(|_| failure("reconstruction envelope encoding failed"))?;
    value["revision"] = serde_json::Value::Null;
    value["payload"]["revision"] = serde_json::Value::Null;
    Ok(value)
}
fn failure(reason: &str) -> BackendError {
    BackendError::Reconstruction {
        reason: reason.to_owned(),
    }
}
fn storage_failure(error: crate::reconstruction::ReconstructionError) -> BackendError {
    failure(&error.to_string())
}
