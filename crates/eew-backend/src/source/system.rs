//! Exact, causal adapter from actual unselected station products to source inputs.
use super::{
    InputProvenance, Run, SourceBasis, SourceRun, configuration_hash, error, execute_timeline,
    pinned_lineage,
};
use crate::{
    BackendError, archive::ArchiveRead, detection::DetectionRun, historical::HistoricalSession,
    scenario::ScheduledProduct,
};
use eew_domain::ContentHash;
use eew_ingest::AdmittedChannelEpoch;
use eew_products::{
    arrival::Phase,
    detection::{DetectionCandidate, ThresholdBasis},
    geometry::GeoPoint,
    phase_pick::{PhaseFamily, PhasePick, PickState},
};
use eew_protocol::{LineageKind, ProducerIdentity, ProductKind};
use eew_source::Observation;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IndeterminatePhasePolicy {
    #[default]
    Exclude,
    /// A conditional interpretation for development fitting, never a new label.
    AssumeP,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SystemSourceConfig {
    pub source: super::HistoricalSourceConfig,
    #[serde(default)]
    pub indeterminate_phase: IndeterminatePhasePolicy,
}

impl SystemSourceConfig {
    pub fn validate(&self) -> Result<(), eew_source::SourceError> {
        self.source.validate()?;
        // Picks already carry actual modeled publication availability. Applying
        // the external-reference delay would create a second onset-based clock.
        if self.source.availability_delay_nanos != 0 {
            return Err(eew_source::SourceError::InvalidConfig(
                "system picks require zero additional availability delay",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct SystemOnsetSummary {
    pub scientific_path_available: bool,
    pub scientific_path_unavailable_reason: Option<String>,
    pub indeterminate_phase: IndeterminatePhasePolicy,
    pub picks_observed: usize,
    pub non_refined_picks: usize,
    pub missing_candidate: usize,
    pub p_assessments: usize,
    pub s_assessments: usize,
    pub indeterminate_excluded: usize,
    pub indeterminate_assumed_p: usize,
}

struct Candidate<'a> {
    product: &'a ScheduledProduct,
    payload: DetectionCandidate,
}

type Epochs<'a> = BTreeMap<String, BTreeMap<ContentHash, &'a AdmittedChannelEpoch>>;

pub(super) fn metadata<'a>(
    candidate: &DetectionCandidate,
    onset: eew_domain::UtcTimestamp,
    epochs: &'a Epochs<'_>,
) -> Option<Vec<&'a AdmittedChannelEpoch>> {
    if candidate.stream.contributing_sources.len() != 3 {
        return None;
    }
    let mut result = Vec::new();
    for source in &candidate.stream.contributing_sources {
        let mut matching = epochs.get(source)?.values().copied().filter(|epoch| {
            epoch.start_utc().unix_nanos() <= i128::from(onset.unix_nanos())
                && epoch
                    .end_utc()
                    .is_none_or(|end| i128::from(onset.unix_nanos()) < end.unix_nanos())
        });
        let epoch = matching.next()?;
        if matching.next().is_some() {
            return None;
        }
        if source == &candidate.stream.canonical_source
            && epoch.epoch_sha256().to_hex() != candidate.stream.metadata_epoch
        {
            return None;
        }
        result.push(epoch);
    }
    if !candidate
        .stream
        .contributing_sources
        .contains(&candidate.stream.canonical_source)
    {
        return None;
    }
    Some(result)
}

/// Pins original producer envelope JSON, not protocol canonical content.
fn product_hash(product: &ScheduledProduct) -> Result<ContentHash, BackendError> {
    let mut hash = Sha256::new();
    hash.update(serde_json::to_vec(&product.envelope).map_err(error)?);
    Ok(ContentHash::from_bytes(hash.finalize().into()))
}

fn product_lineage(
    product: &ScheduledProduct,
    hash: ContentHash,
) -> Result<eew_protocol::LineageReference, BackendError> {
    let mut reference =
        crate::scenario::lineage(LineageKind::Product, product.envelope.product_id.as_str())?;
    reference.sha256 = Some(eew_protocol::Sha256Hex::parse(&hash.to_hex()).map_err(error)?);
    Ok(reference)
}

pub(super) fn candidate_payload(
    product: &ScheduledProduct,
) -> Result<DetectionCandidate, BackendError> {
    candidate_payload_with_response(product, None)
}

pub(super) fn candidate_payload_with_response(
    product: &ScheduledProduct,
    configured: Option<eew_core::ResponseCorrectionProfile>,
) -> Result<DetectionCandidate, BackendError> {
    let candidate: DetectionCandidate =
        serde_json::from_value(product.envelope.payload.clone()).map_err(error)?;
    candidate.validate().map_err(error)?;
    let pipeline = &candidate.lineage.pipeline_identity;
    let response_matches = match configured {
        Some(profile) => pipeline
            .split(" -> ")
            .any(|stage| stage == profile.identity()),
        None => {
            pipeline.contains(eew_core::ResponseCorrectionProfile::CompensatedAnchorV5.identity())
        }
    };
    if candidate.schema_version != eew_products::detection::DETECTION_CANDIDATE_SCHEMA
        || product.operation != eew_protocol::Operation::Upsert
        || product.envelope.revision != eew_protocol::Revision::FIRST
        || product.envelope.lifecycle != eew_protocol::Lifecycle::Active
        || product.envelope.payload_schema_version != candidate.schema_version
        || product.envelope.product_id.as_str()
            != eew_station::envelope::candidate_product_id(&candidate)
        || candidate.detector.threshold_basis != Some(ThresholdBasis::Unselected)
        || !candidate.experimental
        || candidate.warning_capability
        || !candidate.lineage.response_corrected
        || !candidate.lineage.canonical_orientation
        || candidate.lineage.sample_rate_hz != 50.0
        || !response_matches
        || product.envelope.created_utc.utc() != candidate.created_at_utc
        || product.envelope.effective_utc.utc() != candidate.first_crossing_utc
    {
        return Err(error(
            "system source requires original unselected compensated station provenance",
        ));
    }
    Ok(candidate)
}

/// Prepare a separate system-derived source timeline through the same fitter,
/// lifecycle and publisher as external references. No source exists until its
/// assigned picks and candidates were available to the historical service.
pub fn run_system(
    producer: &ProducerIdentity,
    descriptor: &HistoricalSession,
    archive: &ArchiveRead,
    detection: &DetectionRun,
) -> Result<SourceRun, BackendError> {
    run_system_cancellable(producer, descriptor, archive, detection, &|| false)
}
pub(crate) fn run_system_cancellable(
    producer: &ProducerIdentity,
    descriptor: &HistoricalSession,
    archive: &ArchiveRead,
    detection: &impl crate::detection::SourceDetections,
    cancelled: &dyn Fn() -> bool,
) -> Result<SourceRun, BackendError> {
    crate::preparation::checkpoint(cancelled)?;
    let Some(config) = descriptor.system_source_development.as_ref() else {
        return Ok(SourceRun::default());
    };
    config.validate().map_err(error)?;
    let started = Instant::now();
    let mut hash = Sha256::new();
    hash.update(b"eew-system-source-consumed-config/1\0");
    hash.update(
        super::magnitude_configuration_hash(
            configuration_hash(&config.source),
            descriptor,
            Some(detection),
        )
        .as_bytes(),
    );
    hash.update([u8::from(
        config.indeterminate_phase == IndeterminatePhasePolicy::AssumeP,
    )]);
    hash.update(detection.summary().configuration_sha256.as_bytes());
    let config_hash = ContentHash::from_bytes(hash.finalize().into());
    let mut system_producer = producer.clone();
    system_producer.component = "eew-backend/system-onset-source".to_owned();
    system_producer.configuration_sha256 =
        eew_protocol::Sha256Hex::parse(&config_hash.to_hex()).map_err(error)?;
    let mut namespace = Sha256::new();
    namespace.update(b"eew-system-source-authority/1\0");
    namespace.update(config_hash.as_bytes());
    for text in [
        &descriptor.session_id,
        &descriptor.provider,
        &descriptor.endpoint,
        &descriptor.evidence_class,
    ] {
        namespace.update(u64::try_from(text.len()).map_err(error)?.to_le_bytes());
        namespace.update(text.as_bytes());
    }
    namespace.update(descriptor.start_unix_nanos.to_le_bytes());
    // Registry identity is configuration, not future pick content. Prefixes
    // therefore retain their event identities when later products are withheld.
    if let Some(registry) = &detection.summary().descriptor_registry_sha256 {
        namespace.update(registry.as_bytes());
    }
    let mut state = Run::new(
        &config.source,
        descriptor,
        &system_producer,
        ContentHash::from_bytes(namespace.finalize().into()),
        config_hash,
        SourceBasis::SystemOnsets {
            assume_indeterminate_p: config.indeterminate_phase == IndeterminatePhasePolicy::AssumeP,
        },
    )?;
    if super::magnitude::enabled(descriptor) {
        state.enable_magnitude(detection);
    }
    let mut summary = SystemOnsetSummary {
        scientific_path_available: detection.summary().scientific_path_available,
        scientific_path_unavailable_reason: detection
            .summary()
            .scientific_path_unavailable_reason
            .clone(),
        indeterminate_phase: config.indeterminate_phase,
        ..SystemOnsetSummary::default()
    };
    if !summary.scientific_path_available {
        state.output.summary.system_onsets = Some(summary);
        return Ok(state.output);
    }
    let mut epochs: Epochs<'_> = BTreeMap::new();
    for record in archive.normalized() {
        crate::preparation::checkpoint(cancelled)?;
        let epoch = record.metadata().epoch();
        epochs
            .entry(epoch.source().canonical().to_owned())
            .or_default()
            .insert(epoch.epoch_sha256(), epoch);
    }
    let mut candidates = BTreeMap::new();
    for product in detection
        .source_products()
        .iter()
        .filter(|product| product.envelope.product_kind == ProductKind::DetectionObservation)
    {
        crate::preparation::checkpoint(cancelled)?;
        let payload = candidate_payload(product)?;
        if candidates
            .insert(payload.candidate_id.clone(), Candidate { product, payload })
            .is_some()
        {
            return Err(error("duplicate system candidate identity"));
        }
    }
    let mut timeline: BTreeMap<u64, Vec<Observation>> = BTreeMap::new();
    for product in detection
        .source_products()
        .iter()
        .filter(|product| product.envelope.product_kind == ProductKind::PhasePick)
    {
        if started.elapsed() > Duration::from_secs(60) {
            return Err(error("system source input preparation deadline exceeded"));
        }
        summary.picks_observed += 1;
        let pick: PhasePick =
            serde_json::from_value(product.envelope.payload.clone()).map_err(error)?;
        pick.validate().map_err(error)?;
        if pick.state != PickState::Refined {
            summary.non_refined_picks += 1;
            continue;
        }
        let Some(candidate) = candidates.get(&pick.candidate_id) else {
            summary.missing_candidate += 1;
            continue;
        };
        let timing = pick
            .timing
            .as_ref()
            .ok_or_else(|| error("system pick has no availability timeline"))?;
        let created = product.envelope.created_utc.utc();
        let at = u64::try_from(
            created
                .unix_nanos()
                .checked_sub(descriptor.start_unix_nanos)
                .ok_or_else(|| error("system pick availability overflow"))?,
        )
        .map_err(error)?;
        if pick.schema_version != eew_products::phase_pick::PHASE_PICK_SCHEMA
            || product.operation != eew_protocol::Operation::Upsert
            || product.envelope.revision != eew_protocol::Revision::FIRST
            || product.envelope.lifecycle != eew_protocol::Lifecycle::Active
            || product.envelope.payload_schema_version != pick.schema_version
            || product.envelope.product_id.as_str() != eew_station::envelope::pick_product_id(&pick)
            || pick.picker.threshold_basis != Some(ThresholdBasis::Unselected)
            || pick
                .picker
                .refiner
                .as_ref()
                .is_none_or(|refiner| refiner.threshold_basis != Some(ThresholdBasis::Unselected))
            || !pick.experimental
            || pick.warning_capability
            || created != timing.station_processing.utc.product_created_at
            || product.envelope.effective_utc.utc() != pick.onset_utc
            || product.at_ns != at
            || candidate.product.at_ns > at
            || candidate.payload.created_at_utc > created
        {
            return Err(error("system pick provenance or availability mismatch"));
        }
        let (phase, assumed) = match pick.family {
            PhaseFamily::P => {
                summary.p_assessments += 1;
                (Phase::P, false)
            }
            PhaseFamily::S => {
                summary.s_assessments += 1;
                (Phase::S, false)
            }
            PhaseFamily::Indeterminate
                if config.indeterminate_phase == IndeterminatePhasePolicy::AssumeP =>
            {
                summary.indeterminate_assumed_p += 1;
                (Phase::P, true)
            }
            PhaseFamily::Indeterminate => {
                summary.indeterminate_excluded += 1;
                state.output.summary.unsupported_phase += 1;
                continue;
            }
        };
        if created.unix_nanos() >= descriptor.end_exclusive_unix_nanos
            || pick.onset_utc.unix_nanos() < descriptor.start_unix_nanos
            || pick.onset_utc.unix_nanos() >= descriptor.end_exclusive_unix_nanos
        {
            state.output.summary.availability_outside_session += 1;
            continue;
        }
        let Some(metadata) = metadata(&candidate.payload, pick.onset_utc, &epochs) else {
            state.output.summary.metadata_unavailable += 1;
            continue;
        };
        let anchor = metadata
            .iter()
            .find(|epoch| epoch.source().canonical() == candidate.payload.stream.canonical_source)
            .ok_or_else(|| error("metadata anchor missing"))?;
        let Ok(receiver) = GeoPoint::new(
            anchor.latitude_degrees(),
            anchor.longitude_degrees(),
            (anchor.depth_meters() - anchor.elevation_meters()) / 1000.0,
        ) else {
            state.output.summary.metadata_unavailable += 1;
            continue;
        };
        let pick_hash = product_hash(product)?;
        let id = pick_hash.to_hex();
        if state.inputs.contains_key(&id) {
            state.output.summary.duplicate_references += 1;
            continue;
        }
        let mut lineage = vec![
            product_lineage(product, pick_hash)?,
            product_lineage(candidate.product, product_hash(candidate.product)?)?,
        ];
        let mut epoch_pins = Vec::new();
        for epoch in metadata {
            for (prefix, hash) in [
                ("stationxml", epoch.snapshot_sha256()),
                ("metadata-epoch", epoch.epoch_sha256()),
            ] {
                lineage.push(pinned_lineage(LineageKind::ProviderObject, prefix, hash)?);
            }
            epoch_pins.push(serde_json::json!({"source":epoch.source().canonical(),"metadata_snapshot_sha256":epoch.snapshot_sha256(),"metadata_epoch_sha256":epoch.epoch_sha256()}));
        }
        state.inputs.insert(id.clone(), InputProvenance {
            expires_monotonic: None,
            original_id: pick.pick_id.clone(), lineage,
            payload: serde_json::json!({
                "reference_id": id,
                "pick_product_id": product.envelope.product_id,
                "candidate_product_id": candidate.product.envelope.product_id,
                "source": candidate.payload.stream.canonical_source,
                "stream": candidate.payload.stream,
                "provider": descriptor.provider, "endpoint": descriptor.endpoint,
                "arrival_utc": pick.onset_utc, "availability_utc": created,
                "phase_used": phase, "original_phase_assessment": pick.family,
                "phase_assumed": assumed, "original_pick": pick,
                "original_candidate": candidate.payload, "pick_product_sha256": pick_hash,
                "product_digest_representation": "original producer ProductEnvelope serialized with serde_json::to_vec; not protocol canonical content",
                "metadata": epoch_pins,
            }),
        });
        timeline.entry(at).or_default().push(Observation {
            id,
            station_id: format!(
                "{}.{}",
                candidate.payload.stream.network, candidate.payload.stream.station
            ),
            onset_utc: pick.onset_utc,
            phase,
            receiver,
        });
        state.output.summary.admitted_observations += 1;
        if timeline.len() > config.source.maximum_updates {
            return Err(error("system source update capacity exceeded"));
        }
        if timeline[&at].len() > config.source.fitting.maximum_observations {
            return Err(error("simultaneous system onset capacity exceeded"));
        }
    }
    state.output.summary.system_onsets = Some(summary);
    execute_timeline(state, timeline, started, cancelled)
}
