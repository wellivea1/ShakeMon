//! Owned preparation result and rollback-safe historical activation.

use crate::replay_schedule::PreparationSchedule;

use super::{
    BackendError, BackendMode, BackendService, Command, CommandOutcome, CommandStatus,
    ErrorCategory, OpenSession, Operation, Path, ProducerIdentity, ProtocolTimestamp, Rate,
    Recoverability, Sha256Hex,
};

pub(crate) struct PreparedReplay {
    session: OpenSession,
    baseline: Vec<eew_protocol::ProductEnvelope>,
    scheduled: std::sync::Arc<[crate::replay_schedule::RetainedProduct]>,
    summary: crate::detection::DetectionRunSummary,
    origin: ProtocolTimestamp,
    health: crate::FeedHealth,
}

fn prepare_jma_review(
    producer: &ProducerIdentity,
    descriptor: &crate::historical::HistoricalSession,
    verified: &mut crate::historical::VerifiedSession,
    envelope: &mut eew_protocol::ProductEnvelope,
) -> Result<Option<crate::scenario::ScheduledProduct>, String> {
    let (session_start, session_end) = verified.span().map_err(|e| e.to_string())?;
    let Some(file) = verified
        .files_mut()
        .iter_mut()
        .find(|f| f.reference.kind == crate::historical::ReferenceKind::ReviewedJmaIntensities)
    else {
        return Ok(None);
    };
    use eew_products::jma_bulletin::{Bulletin, PRODUCT_ID, SCHEMA};
    use eew_protocol::{Lifecycle, LineageKind, ProductKind, Revision, Sha256Hex};
    let bytes = file
        .take_verified_bytes()
        .ok_or("JMA bulletin bytes unavailable")?;
    let data: Bulletin = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    data.validate().map_err(|e| e.to_string())?;
    if descriptor
        .external_reference
        .as_ref()
        .is_none_or(|r| r.event_id != data.catalog_event_id)
    {
        return Err("JMA bulletin catalogue event does not match the session".into());
    }
    use sha2::{Digest, Sha256};
    let payload = serde_json::to_value(&data).map_err(|e| e.to_string())?;
    let payload_hash = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&payload).map_err(|e| e.to_string())?)
    );
    envelope.payload["jma_bulletin"] = serde_json::json!({
        "event_id":data.catalog_event_id,"stations":data.stations.len(),
        "file_sha256":file.reference.sha256,"payload_sha256":payload_hash,
    });
    let mut lineage = crate::scenario::lineage(LineageKind::Product, "session.open")
        .map_err(|e| e.to_string())?;
    let session_hash = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&envelope.payload).map_err(|e| e.to_string())?)
    );
    lineage.sha256 = Some(Sha256Hex::parse(&session_hash).map_err(|e| e.to_string())?);
    let mut inputs = vec![lineage];
    for (id, hash) in [
        ("jma.bulletin", &data.bulletin_sha256),
        ("jma.station-epochs", &data.station_epochs_sha256),
    ] {
        let mut reference =
            crate::scenario::lineage(LineageKind::ProviderObject, id).map_err(|e| e.to_string())?;
        reference.sha256 = Some(Sha256Hex::parse(hash).map_err(|e| e.to_string())?);
        inputs.push(reference);
    }
    let end = ProtocolTimestamp::from_utc(session_end);
    let span = i128::from(session_end.unix_nanos()) - i128::from(session_start.unix_nanos());
    Ok(Some(crate::scenario::ScheduledProduct {
        at_ns: u64::try_from(span).map_err(|e| e.to_string())?,
        operation: Operation::Upsert,
        envelope: crate::scenario::envelope(
            producer,
            end,
            PRODUCT_ID,
            ProductKind::StationGroundMotion,
            SCHEMA,
            Revision::FIRST,
            Lifecycle::Final,
            inputs,
            payload,
        )
        .map_err(|e| e.to_string())?,
    }))
}

impl PreparedReplay {
    pub(crate) fn prepare(
        producer: &ProducerIdentity,
        path: &Path,
        include_digest: bool,
    ) -> Result<Self, String> {
        Self::prepare_inner(producer, path, include_digest, None, &|| false)
    }

    pub(crate) fn prepare_cancellable(
        producer: &ProducerIdentity,
        path: &Path,
        expected_digest: Option<Sha256Hex>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Self, String> {
        Self::prepare_inner(
            producer,
            path,
            expected_digest.is_some(),
            expected_digest,
            cancelled,
        )
    }

    fn prepare_inner(
        producer: &ProducerIdentity,
        path: &Path,
        include_digest: bool,
        expected_digest: Option<Sha256Hex>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Self, String> {
        crate::preparation::checkpoint(cancelled).map_err(|error| error.to_string())?;
        let mut verified =
            crate::historical::verify_file_path_cancellable(path, expected_digest, cancelled)
                .map_err(|error| error.to_string())?;
        let archive = crate::archive::read_session_cancellable(&mut verified, cancelled)
            .map_err(|error| error.to_string())?;
        let descriptor = verified.descriptor().clone();
        let (session_start, _) = verified.span().map_err(|error| error.to_string())?;
        let session_origin = ProtocolTimestamp::from_utc(session_start);
        // The scientific run is computed before the session envelope so the
        // value-free availability/refusal state reaches every client in the
        // same coherent product that says which session is open.
        let mut detection = crate::detection::run_prepared(
            producer,
            session_origin,
            &descriptor,
            &archive,
            cancelled,
        )
        .map_err(|error| error.to_string())?;
        let source = crate::source::run_with_detection_cancellable(
            producer,
            &descriptor,
            &archive,
            &detection,
            cancelled,
        )
        .map_err(|error| error.to_string())?;
        let system_source = crate::source::run_system_cancellable(
            producer,
            &descriptor,
            &archive,
            &detection,
            cancelled,
        )
        .map_err(|error| error.to_string())?;
        detection.release_source_inputs();
        let post_event = crate::post_event::run_products(
            producer,
            &descriptor,
            detection.summary(),
            detection.schedule_view(),
            cancelled,
        )
        .map_err(|error| error.to_string())?;
        // The session is published as a product so a console can show what is
        // open, what it was verified against, and what it actually held --
        // including the records that would not admit.
        let mut envelope = crate::scenario::session_envelope(
            producer,
            session_origin,
            &descriptor,
            archive.records_read(),
            archive.refused_count(),
            detection.summary(),
        )
        .map_err(|error| error.to_string())?;
        if include_digest && let Some((_, digest)) = verified.descriptor_origin() {
            envelope.payload["descriptor_sha256"] = serde_json::json!(digest);
        }
        let epochs = archive.channel_geography(&descriptor);
        if !epochs.is_empty() {
            envelope.payload["channel_geography"] = serde_json::Value::Array(epochs);
        }
        if source.summary.enabled {
            envelope.payload["source_development"] =
                serde_json::to_value(&source.summary).map_err(|error| error.to_string())?;
        }
        if system_source.summary.enabled {
            envelope.payload["system_source_development"] =
                serde_json::to_value(&system_source.summary).map_err(|error| error.to_string())?;
        }
        if let Some(motion) = &detection.summary().station_motion {
            envelope.payload["station_motion_development"] =
                serde_json::to_value(motion).map_err(|error| error.to_string())?;
        }
        if post_event.summary.enabled {
            envelope.payload["post_event_review_development"] =
                serde_json::to_value(&post_event.summary).map_err(|error| error.to_string())?;
        }

        // The reviewed reference, when the session supplies one, goes out in
        // the same batch as the session itself. Publishing it later would let a
        // console draw a map of the session before it knew what the session was
        // centred on.
        let bulletin = prepare_jma_review(producer, &descriptor, &mut verified, &mut envelope)?;
        let mut batch = vec![(Operation::Upsert, envelope)];
        if let Some(reference) = &descriptor.external_reference {
            batch.push((
                Operation::Upsert,
                crate::scenario::external_reference_envelope(
                    producer,
                    session_origin,
                    reference,
                    &descriptor.evidence_class,
                )
                .map_err(|error| error.to_string())?,
            ));
        }

        let archive_baseline = batch
            .into_iter()
            .map(|(_operation, envelope)| envelope)
            .collect();
        // What the input now is. Counted from what actually admitted: a
        // channel the descriptor names and the archive did not deliver is
        // silent, and a feed panel that omitted it would show a complete
        // station set for a session missing a component.
        let delivering = u32::try_from(
            descriptor
                .channels
                .iter()
                .filter(|source| !archive.runs_for(source).is_empty())
                .count(),
        )
        .unwrap_or(u32::MAX);
        let newest_data_utc = archive
            .newest_data_nanos()
            .and_then(|nanos| eew_domain::UtcTimestamp::from_unix_nanos(nanos).ok())
            .and_then(|instant| ProtocolTimestamp::from_utc(instant).render().ok());
        let health = crate::feed::FeedHealth::archive(&descriptor, delivering, newest_data_utc);

        crate::preparation::checkpoint(cancelled).map_err(|error| error.to_string())?;
        let summary = detection.summary().clone();
        let mut scheduled = detection.into_schedule();
        scheduled
            .extend_products(source.scheduled, cancelled)
            .map_err(|error| error.to_string())?;
        scheduled
            .extend_products(system_source.scheduled, cancelled)
            .map_err(|error| error.to_string())?;
        scheduled
            .extend_products(post_event.scheduled, cancelled)
            .map_err(|error| error.to_string())?;
        scheduled
            .extend_products(bulletin, cancelled)
            .map_err(|e| e.to_string())?;
        scheduled.sort_products();
        crate::preparation::checkpoint(cancelled).map_err(|error| error.to_string())?;
        let scheduled = scheduled.finish();
        Ok(Self {
            session: OpenSession { verified, archive },
            baseline: archive_baseline,
            scheduled,
            summary,
            origin: session_origin,
            health,
        })
    }

    pub(super) fn prepare_for_reconstruction(
        producer: &ProducerIdentity,
        path: &Path,
        products: &[eew_protocol::ProductEnvelope],
    ) -> Result<Self, String> {
        // Preserve session bodies and the derived lineage hashes of their original format.
        let include_digest = products.iter().any(|product| {
            product.product_kind == eew_protocol::ProductKind::HistoricalSession
                && product.payload.get("descriptor_sha256").is_some()
        });
        Self::prepare(producer, path, include_digest)
    }
}

impl BackendService {
    pub(crate) fn preparation_identity_conflict(&mut self, command: &Command) -> CommandOutcome {
        self.rejection(
            command,
            ErrorCategory::MalformedMessage,
            "pending command identity already names different content",
            Recoverability::Fatal,
        )
    }
    pub(crate) fn admit_preparation(
        &mut self,
        command: &Command,
    ) -> Result<(ProducerIdentity, std::path::PathBuf), Box<CommandOutcome>> {
        if let Some(outcome) = self.preflight_command(command) {
            return Err(Box::new(outcome));
        }
        let Some(path) = &command.arguments.descriptor_path else {
            return Err(Box::new(self.reject(
                command,
                ErrorCategory::CommandRejected,
                "opening a replay requires a session descriptor path",
                Recoverability::RetrySameConnection,
            )));
        };
        if self.reconstruction_file.is_some() && !Path::new(path).is_absolute() {
            return Err(Box::new(self.reject(
                command,
                ErrorCategory::NotFound,
                "development replay reconstruction requires an absolute descriptor path",
                Recoverability::RetrySameConnection,
            )));
        }
        Ok((self.producer.clone(), std::path::PathBuf::from(path)))
    }

    pub(crate) fn finish_preparation(
        &mut self,
        command: &Command,
        prepared: Result<PreparedReplay, String>,
    ) -> CommandOutcome {
        if let Some(outcome) = self.preflight_command(command) {
            return outcome;
        }
        let result = prepared.and_then(|prepared| {
            self.activate_requested_replay(prepared, command.arguments.expected_descriptor_sha256)
        });
        if let Err(reason) = result {
            return self.reject(
                command,
                ErrorCategory::NotFound,
                &reason,
                Recoverability::RetrySameConnection,
            );
        }
        let snapshot = if std::mem::take(&mut self.pending_resnapshot) {
            Some(self.snapshot())
        } else {
            None
        };
        let outcome = CommandOutcome {
            result: self.completed_result(command, None),
            delta: None,
            snapshot,
        };
        self.remember(command, &outcome);
        outcome
    }

    pub(crate) fn supersede_preparation(&mut self, command: &Command) -> CommandOutcome {
        let mut outcome = self.rejection(
            command,
            ErrorCategory::CommandRejected,
            "historical preparation or replay work superseded before adoption",
            Recoverability::RetrySameConnection,
        );
        outcome.result.status = CommandStatus::Superseded;
        self.remember(command, &outcome);
        outcome
    }

    /// Only replay fields move through the private staging service. Scientific
    /// bodies, archive buffers and the old store are moved, never deep-cloned.
    /// Authorities, sites, clocks and persistence handles stay on this owner.
    fn swap_replay_state(&mut self, other: &mut Self) {
        macro_rules! swap { ($($field:ident),+ $(,)?) => { $(std::mem::swap(&mut self.$field, &mut other.$field);)+ }; }
        swap!(
            stream_epoch,
            stream_generation,
            mode,
            store,
            origin,
            position_ns,
            run_state,
            rate,
            replay_motor,
            session,
            archive_baseline,
            archive_detections,
            detection_summary,
            feed,
            feed_revision,
            completed,
            message_counter,
            pending_resnapshot,
            lifecycle_view_stamp,
            decision_view_stamp,
            owner_view_context,
            site_policy,
            site_policy_epoch
        );
    }

    pub(super) fn activate_requested_replay(
        &mut self,
        prepared: PreparedReplay,
        expected_descriptor_sha256: Option<Sha256Hex>,
    ) -> Result<(), String> {
        let verified_digest = prepared
            .session
            .verified
            .descriptor_origin()
            .map(|(_, hash)| hash);
        if expected_descriptor_sha256.is_some() && expected_descriptor_sha256 != verified_digest {
            return Err(crate::historical::SessionError::DescriptorDigestMismatch.to_string());
        }
        self.activate_prepared_replay(prepared)
            .map_err(|error| error.to_string())
    }

    pub(crate) fn activate_prepared_replay(
        &mut self,
        prepared: PreparedReplay,
    ) -> Result<(), BackendError> {
        if self.live_station.is_some() || self.mode == BackendMode::LiveShadow {
            return Err(BackendError::HistoricalSessionInvalid {
                reason: "replay activation is unavailable in development live shadow".to_owned(),
            });
        }
        let mut prior = Self::new_with_site_registry_and_publication_clock(
            self.service_instance_id.as_str(),
            self.stream_epoch.as_str(),
            self.producer.clone(),
            self.demo_origin,
            self.limits,
            self.sites.clone(),
            self.publication_clock.clone(),
        )?;
        self.swap_replay_state(&mut prior);
        self.stream_generation = prior.stream_generation;
        self.feed_revision = prior.feed_revision;
        self.message_counter = prior.message_counter;
        self.replay_motor = prior.replay_motor.clone();
        let result = (|| {
            self.mode = BackendMode::ArchiveReplay;
            self.session = Some(std::sync::Arc::new(prepared.session));
            self.archive_baseline = prepared.baseline;
            self.archive_detections = prepared.scheduled;
            self.detection_summary = Some(prepared.summary);
            self.origin = prepared.origin;
            self.rate = Rate::ORIGINAL;
            self.revise_feed(&prepared.health)?;
            self.reset_stream(0)?;
            self.rebase_replay()?;
            self.snapshot()
                .validate_publication_draft(self.limits)
                .map_err(|error| BackendError::HistoricalSessionInvalid {
                    reason: error.to_string(),
                })?;
            self.validate_reconstruction_draft()?;
            Ok(())
        })();
        if result.is_err() {
            self.swap_replay_state(&mut prior);
        }
        result
    }
}

#[cfg(test)]
mod tests;
