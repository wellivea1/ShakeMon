//! Post-session review is derived separately from the original publication path.

use crate::{
    BackendError, detection::DetectionRun, historical::HistoricalSession,
    scenario::ScheduledProduct,
};
use eew_domain::UtcTimestamp;
use eew_products::{
    ground_motion_v2::StationMotionObservation,
    post_event::{METHOD, QUALIFICATION, ReviewCounts, ReviewPeak, SCHEMA, StationMotionReview},
};
use eew_protocol::{
    Lifecycle, LineageKind, LineageReference, Operation, ProducerIdentity, ProductKind,
    ProtocolTimestamp, Revision, Sha256Hex,
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Serialize)]
pub struct ReviewRunSummary {
    pub enabled: bool,
    pub available: bool,
    pub unavailable_reason: Option<&'static str>,
    pub products: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_available_unix_nanos: Option<i64>,
    pub qualification: &'static str,
}

pub struct ReviewRun {
    pub summary: ReviewRunSummary,
    pub scheduled: Vec<ScheduledProduct>,
}

fn failed(error: impl std::fmt::Display) -> BackendError {
    BackendError::HistoricalSessionInvalid {
        reason: format!("post-event review: {error}"),
    }
}

struct Held {
    counts: ReviewCounts,
    manifest: Sha256,
    first: StationMotionObservation,
    pga: Option<ReviewPeak>,
    pgv: Option<ReviewPeak>,
    last_available: UtcTimestamp,
}

pub fn run(
    producer: &ProducerIdentity,
    descriptor: &HistoricalSession,
    detection: &DetectionRun,
) -> Result<ReviewRun, BackendError> {
    run_cancellable(producer, descriptor, detection, &|| false)
}

pub(crate) fn run_cancellable(
    producer: &ProducerIdentity,
    descriptor: &HistoricalSession,
    detection: &DetectionRun,
    cancelled: &dyn Fn() -> bool,
) -> Result<ReviewRun, BackendError> {
    run_products(
        producer,
        descriptor,
        detection.summary(),
        crate::replay_schedule::ScheduleView::Original(detection.scheduled()),
        cancelled,
    )
}

pub(crate) fn run_products(
    producer: &ProducerIdentity,
    descriptor: &HistoricalSession,
    summary: &crate::detection::DetectionRunSummary,
    products: crate::replay_schedule::ScheduleView<'_>,
    cancelled: &dyn Fn() -> bool,
) -> Result<ReviewRun, BackendError> {
    crate::preparation::checkpoint(cancelled)?;
    let enabled = descriptor
        .station_motion_development
        .as_ref()
        .is_some_and(|c| c.post_event_review_development);
    let mut result = ReviewRun {
        summary: ReviewRunSummary {
            enabled,
            available: false,
            unavailable_reason: None,
            products: 0,
            review_available_unix_nanos: None,
            qualification: QUALIFICATION,
        },
        scheduled: Vec::new(),
    };
    if !enabled {
        return Ok(result);
    }
    if !summary.scientific_path_available || summary.records_beyond_limit != 0 {
        result.summary.unavailable_reason = Some("complete_scientific_run_unavailable");
        return Ok(result);
    }
    let start = UtcTimestamp::from_unix_nanos(descriptor.start_unix_nanos).map_err(failed)?;
    let end = UtcTimestamp::from_unix_nanos(descriptor.end_exclusive_unix_nanos).map_err(failed)?;
    let mut groups: BTreeMap<String, Held> = BTreeMap::new();
    for index in 0..products.len() {
        crate::preparation::checkpoint(cancelled)?;
        if products.motion_operation(index)? != Some(Operation::Upsert) {
            continue;
        }
        let scheduled = products.read(index)?;
        let envelope = &scheduled.envelope;
        let motion: StationMotionObservation =
            serde_json::from_value(envelope.payload.clone()).map_err(failed)?;
        motion.validate().map_err(failed)?;
        if motion.observation_id != envelope.product_id.as_str()
            || motion.available_at_utc != envelope.created_utc.utc()
            || motion.session_start_utc != start
        {
            return Err(failed("original motion identity/clock mismatch"));
        }
        let held = groups
            .entry(motion.observation_id.clone())
            .or_insert_with(|| Held {
                counts: ReviewCounts::default(),
                manifest: Sha256::new(),
                first: motion.clone(),
                pga: None,
                pgv: None,
                last_available: end,
            });
        if held.first.station_id != motion.station_id
            || held.first.component_group != motion.component_group
            || held.first.pipeline_configuration_sha256 != motion.pipeline_configuration_sha256
            || held.first.pipeline_identity != motion.pipeline_identity
            || held.first.waveform_provider != motion.waveform_provider
            || held.first.waveform_endpoint != motion.waveform_endpoint
        {
            return Err(failed("original motion scope changed"));
        }
        // Every submitted window contributes, including unavailable/clipped ones.
        // Expiry envelopes do not represent new physical observations.
        let bytes = serde_json::to_vec(envelope).map_err(failed)?;
        held.manifest
            .update(u64::try_from(bytes.len()).map_err(failed)?.to_le_bytes());
        held.manifest.update(bytes);
        held.counts.windows += 1;
        held.counts.clipped += u64::from(motion.clipped == Some(true));
        held.counts.clipping_unknown += u64::from(motion.clipped.is_none());
        held.counts.conversion_resets += u64::from(motion.conversion_reset.is_some());
        held.last_available = held.last_available.max(motion.available_at_utc);
        let hash = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&envelope.payload).map_err(failed)?)
        );
        for (measurement, best, unavailable) in [
            (&motion.pga, &mut held.pga, &mut held.counts.pga_unavailable),
            (&motion.pgv, &mut held.pgv, &mut held.counts.pgv_unavailable),
        ] {
            let Some(peaks) = measurement
                .peaks
                .as_ref()
                .filter(|_| motion.clipped != Some(true))
            else {
                *unavailable += 1;
                continue;
            };
            let amplitude = peaks.north.max(peaks.east);
            if best
                .as_ref()
                .is_none_or(|old| amplitude > old.horizontal_amplitude_si)
            {
                *best = Some(ReviewPeak {
                    input_product_id: envelope.product_id.as_str().to_owned(),
                    input_revision: envelope.revision.get(),
                    input_created_utc: envelope.created_utc.utc(),
                    input_effective_utc: envelope.effective_utc.utc(),
                    input_payload_sha256: hash.clone(),
                    horizontal_amplitude_si: amplitude,
                    input: envelope.payload.clone(),
                });
            }
        }
    }
    if groups.is_empty() {
        result.summary.unavailable_reason = Some("no_retained_station_motion_windows");
        return Ok(result);
    }
    let config_hash = Sha256::digest(serde_json::to_vec(descriptor).map_err(failed)?);
    let config_hex = format!("{config_hash:x}");
    let mut review_producer = producer.clone();
    review_producer.component = "eew-backend/post-event-review".to_owned();
    review_producer.configuration_sha256 = Sha256Hex::parse(&config_hex).map_err(failed)?;
    for (original_id, held) in groups {
        let identity_hash = Sha256::digest(
            serde_json::to_vec(&(SCHEMA, &config_hex, original_id)).map_err(failed)?,
        );
        let product_id = format!("post-event.station.{identity_hash:x}");
        let review = StationMotionReview {
            schema_version: SCHEMA.to_owned(),
            product_id: product_id.clone(),
            session_id: descriptor.session_id.clone(),
            station_id: held.first.station_id,
            component_group: held.first.component_group,
            session_start_utc: start,
            session_end_exclusive_utc: end,
            available_at_utc: held.last_available,
            input_manifest_sha256: format!("{:x}", held.manifest.finalize()),
            counts: held.counts,
            run_unavailable_windows: summary.unavailable_windows,
            run_refused_records: summary.records_refused,
            run_not_normalized_records: summary.records_not_normalized,
            pga: held.pga,
            pgv: held.pgv,
            method: METHOD.to_owned(),
            processing_status: "final_post_session_review_of_causal_windows".to_owned(),
            review_only: true,
            experimental: true,
            warning_capability: false,
            qualification: QUALIFICATION.to_owned(),
        };
        review.validate().map_err(failed)?;
        let mut lineage = Vec::new();
        for peak in [&review.pga, &review.pgv].into_iter().flatten() {
            let reference = LineageReference {
                kind: LineageKind::Product,
                id: crate::identity(&peak.input_product_id)?,
                sha256: Some(Sha256Hex::parse(&peak.input_payload_sha256).map_err(failed)?),
            };
            if !lineage.contains(&reference) {
                lineage.push(reference);
            }
        }
        let envelope = crate::scenario::envelope(
            &review_producer,
            ProtocolTimestamp::from_utc(review.available_at_utc),
            &product_id,
            ProductKind::StationGroundMotion,
            SCHEMA,
            Revision::FIRST,
            Lifecycle::Final,
            lineage,
            serde_json::to_value(&review).map_err(failed)?,
        )?;
        let at_ns = u64::try_from(
            i128::from(review.available_at_utc.unix_nanos()) - i128::from(start.unix_nanos()),
        )
        .map_err(failed)?;
        result.scheduled.push(ScheduledProduct {
            at_ns,
            operation: Operation::Upsert,
            envelope,
        });
    }
    result.summary.available = true;
    result.summary.products = result.scheduled.len();
    result.summary.review_available_unix_nanos = result
        .scheduled
        .iter()
        .map(|s| s.envelope.created_utc.unix_nanos())
        .max();
    Ok(result)
}
