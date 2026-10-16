//! Bounded historical local envelopes from actual independent motion products.
use crate::{BackendError, historical::HistoricalSession, scenario::ScheduledProduct};
use eew_products::{
    direct_motion::{self, DirectMotionNowcast, MotionMeasure, NowcastInput},
    ground_motion_v2::StationMotionObservation,
};
use eew_protocol::{
    Lifecycle, LineageKind, Operation, ProducerIdentity, ProductKind, ProtocolTimestamp, Revision,
    Sha256Hex,
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

const MAXIMUM_COMPARISONS: usize = 50_000_000;
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub struct NowcastSummary {
    pub window_products: u64,
    pub expiry_products: u64,
    pub pga_supported_cells: u64,
    pub pgv_supported_cells: u64,
    pub cell_comparisons: u64,
    pub superseded_age_deadlines: u64,
}
fn invalid(e: impl std::fmt::Display) -> BackendError {
    BackendError::HistoricalSessionInvalid {
        reason: format!("direct motion nowcast: {e}"),
    }
}

pub(crate) fn run(
    producer: &ProducerIdentity,
    descriptor: &HistoricalSession,
    parents: crate::replay_schedule::ScheduleView<'_>,
    cancelled: &dyn Fn() -> bool,
) -> Result<(Vec<ScheduledProduct>, NowcastSummary), BackendError> {
    crate::preparation::checkpoint(cancelled)?;
    let Some(motion_config) = &descriptor.station_motion_development else {
        return Ok((Vec::new(), NowcastSummary::default()));
    };
    let Some(config) = &motion_config.direct_nowcast else {
        return Ok((Vec::new(), NowcastSummary::default()));
    };
    config.validate().map_err(invalid)?;
    let started = Instant::now();
    let mut hasher = Sha256::new();
    hasher.update(direct_motion::MODEL_ID.as_bytes());
    hasher.update(serde_json::to_vec(config).map_err(invalid)?);
    hasher.update([u8::from(motion_config.mmi_development)]);
    if motion_config.mmi_development {
        for c in eew_products::intensity::worden_bilinear_coefficients()
            .into_iter()
            .flatten()
        {
            hasher.update(c.to_le_bytes());
        }
    }
    let configuration = Sha256Hex::parse(&format!("{:x}", hasher.finalize())).map_err(invalid)?;
    let mut hasher = Sha256::new();
    hasher.update(configuration.to_hex().as_bytes());
    hasher.update(descriptor.session_id.as_bytes());
    hasher.update(descriptor.start_unix_nanos.to_le_bytes());
    let namespace = format!("{:x}", hasher.finalize());
    let mut producer = producer.clone();
    producer.component = "eew-backend/direct-observed-motion".to_owned();
    producer.configuration_sha256 = configuration;
    let mut timeline = BTreeMap::<u64, Vec<(bool, String, usize)>>::new();
    for index in 0..parents.len() {
        crate::preparation::checkpoint(cancelled)?;
        if parents.motion_operation(index)?.is_none() {
            continue;
        }
        let parent = parents.read(index)?;
        timeline.entry(parent.at_ns).or_default().push((
            parent.operation == Operation::Upsert,
            parent.envelope.product_id.as_str().to_owned(),
            index,
        ));
        if parent.operation == Operation::Upsert {
            let observation: StationMotionObservation =
                serde_json::from_value(parent.envelope.payload.clone()).map_err(invalid)?;
            for measurement in [&observation.pga, &observation.pgv] {
                if let Some(end) = measurement.valid_grid_end_exclusive_utc {
                    let deadline = end
                        .unix_nanos()
                        .checked_sub(20_000_000)
                        .and_then(|t| t.checked_add(config.maximum_data_age_nanos))
                        .and_then(|t| t.checked_sub(descriptor.start_unix_nanos))
                        .and_then(|t| u64::try_from(t).ok())
                        .ok_or_else(|| invalid("age deadline overflow"))?;
                    if deadline >= parent.at_ns
                        && deadline
                            < u64::try_from(
                                descriptor.end_exclusive_unix_nanos - descriptor.start_unix_nanos,
                            )
                            .map_err(invalid)?
                    {
                        let _event = timeline.entry(deadline).or_default();
                    }
                }
            }
        }
    }
    let mut inputs = BTreeMap::<String, NowcastInput>::new();
    let mut output = Vec::new();
    let mut summary = NowcastSummary::default();
    let mut generation = 0_u64;
    let mut revision = 0_u64;
    let mut active = false;
    let mut comparisons = 0_usize;
    for (at, mut changes) in timeline {
        crate::preparation::checkpoint(cancelled)?;
        if started.elapsed() > Duration::from_secs(120) {
            return Err(invalid("preparation deadline exceeded; no prefix adopted"));
        }
        let now = descriptor
            .start_unix_nanos
            .checked_add(i64::try_from(at).map_err(invalid)?)
            .ok_or_else(|| invalid("publication time overflow"))?;
        inputs.retain(|_, input| input.expiry_unix_nanos > now);
        // Renewal replaces a window's age timer. Old timers may remain in this
        // bounded preparation timeline, but must not create identical revisions.
        if changes.is_empty()
            && !inputs.values().any(|input| {
                [&input.motion.pga, &input.motion.pgv]
                    .iter()
                    .any(|measurement| {
                        measurement.peaks.is_some()
                            && measurement.valid_grid_end_exclusive_utc.is_some_and(|end| {
                                end.unix_nanos()
                                    .checked_sub(20_000_000)
                                    .and_then(|t| t.checked_add(config.maximum_data_age_nanos))
                                    == Some(now)
                            })
                    })
            })
        {
            summary.superseded_age_deadlines += 1;
            continue;
        }

        changes.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
        for (_, _, index) in changes {
            crate::preparation::checkpoint(cancelled)?;
            let parent = parents.read(index)?;
            let id = parent.envelope.product_id.as_str();
            if parent.operation == Operation::Upsert {
                parent.envelope.validate().map_err(invalid)?;
                let observation: StationMotionObservation =
                    serde_json::from_value(parent.envelope.payload.clone()).map_err(invalid)?;
                observation.validate().map_err(invalid)?;
                if observation.observation_id != id
                    || observation.available_at_utc.unix_nanos()
                        != parent.envelope.created_utc.unix_nanos()
                    || parent.envelope.created_utc.unix_nanos() != now
                {
                    return Err(invalid(
                        "original motion publication identity/time mismatch",
                    ));
                }
                let expiry = parent
                    .envelope
                    .expiry_utc
                    .ok_or_else(|| invalid("motion lease missing"))?
                    .unix_nanos();
                let site_id = observation
                    .station_id
                    .split('.')
                    .take(2)
                    .collect::<Vec<_>>()
                    .join(".");
                let _old = inputs.insert(
                    id.to_owned(),
                    NowcastInput {
                        site_id,
                        motion: observation,
                        revision: parent.envelope.revision.get(),
                        payload_sha256: format!(
                            "{:x}",
                            Sha256::digest(
                                serde_json::to_vec(&parent.envelope.payload).map_err(invalid)?
                            )
                        ),
                        expiry_unix_nanos: expiry,
                    },
                );
            } else {
                let _old = inputs.remove(id);
            }
        }
        if inputs.len() > direct_motion::MAX_INPUTS {
            return Err(invalid("input capacity exceeded; no prefix adopted"));
        }
        if inputs.is_empty() && !active {
            continue;
        }
        let terminal = inputs.is_empty();
        if !active {
            generation = generation
                .checked_add(1)
                .ok_or_else(|| invalid("generation overflow"))?;
            revision = 0;
        }
        revision = revision
            .checked_add(1)
            .ok_or_else(|| invalid("revision overflow"))?;
        let expiry = inputs
            .values()
            .map(|i| i.expiry_unix_nanos)
            .max()
            .unwrap_or(now);
        let values: Vec<_> = inputs.values().cloned().collect();
        comparisons = comparisons
            .checked_add(
                config
                    .grid
                    .cell_count()
                    .checked_mul(values.len())
                    .and_then(|v| v.checked_mul(2))
                    .ok_or_else(|| invalid("work overflow"))?,
            )
            .ok_or_else(|| invalid("work overflow"))?;
        if comparisons > MAXIMUM_COMPARISONS
            || parents.len() + output.len() + 2 > motion_config.maximum_products
        {
            return Err(invalid(
                "complete run exceeds work/product capacity; no prefix adopted",
            ));
        }
        for measure in [MotionMeasure::Pga, MotionMeasure::Pgv] {
            crate::preparation::checkpoint(cancelled)?;
            let id = format!("direct-motion.{namespace}.{generation}.{}", measure.label());
            let cells = direct_motion::compute_cells(
                config,
                measure,
                now,
                &values,
                motion_config.mmi_development,
            )
            .map_err(invalid)?;
            let supported = u64::try_from(cells.iter().filter(|c| c.value_si.is_some()).count())
                .map_err(invalid)?;
            match measure {
                MotionMeasure::Pga => summary.pga_supported_cells += supported,
                MotionMeasure::Pgv => summary.pgv_supported_cells += supported,
            }
            let frame = DirectMotionNowcast {
                live_timing: None,
                schema_version: direct_motion::SCHEMA.to_owned(),
                product_id: id.clone(),
                revision,
                model_id: direct_motion::MODEL_ID.to_owned(),
                configuration_sha256: configuration.to_hex(),
                config: config.clone(),
                measure,
                session_start_unix_nanos: descriptor.start_unix_nanos,
                available_at_unix_nanos: now,
                expiry_unix_nanos: expiry,
                inputs: values.clone(),
                cells,
                include_mmi: motion_config.mmi_development,
                mmi_coefficient_bits_sha256: motion_config.mmi_development.then(|| {
                    eew_products::intensity::WORDEN_BILINEAR_COEFFICIENT_BITS_SHA256.to_owned()
                }),
                experimental: true,
                warning_capability: false,
                qualification: direct_motion::QUALIFICATION.to_owned(),
            };
            // Inputs and cells were checked by compute_cells. Readers independently
            // recompute the declared operator; repeating it here adds preparation work.
            let envelope = native_envelope(
                &producer,
                &frame,
                terminal,
                terminal.then_some("all station motion leases expired"),
            )?;
            if terminal {
                summary.expiry_products += 1;
            } else {
                summary.window_products += 1;
            }
            output.push(ScheduledProduct {
                at_ns: at,
                operation: if terminal {
                    Operation::Expire
                } else {
                    Operation::Upsert
                },
                envelope,
            });
        }
        active = !terminal;
    }
    summary.cell_comparisons = u64::try_from(comparisons).map_err(invalid)?;
    Ok((output, summary))
}

/// Shared original-body native projection for historical and live consumers.
pub(crate) fn native_envelope(
    producer: &ProducerIdentity,
    frame: &DirectMotionNowcast,
    terminal: bool,
    reason: Option<&str>,
) -> Result<eew_protocol::ProductEnvelope, BackendError> {
    let mut lineage = Vec::new();
    for input in &frame.inputs {
        let mut reference = crate::scenario::lineage(
            LineageKind::Product,
            &format!("{}:{}", input.motion.observation_id, input.revision),
        )?;
        reference.sha256 = Some(Sha256Hex::parse(&input.payload_sha256).map_err(invalid)?);
        lineage.push(reference);
    }
    let time = ProtocolTimestamp::from_utc(
        eew_domain::UtcTimestamp::from_unix_nanos(frame.available_at_unix_nanos)
            .map_err(invalid)?,
    );
    let mut envelope = crate::scenario::envelope(
        producer,
        time,
        &frame.product_id,
        ProductKind::GroundMotionGrid,
        &frame.schema_version,
        Revision::new(frame.revision).map_err(invalid)?,
        if terminal {
            Lifecycle::Expired
        } else {
            Lifecycle::Active
        },
        lineage,
        serde_json::to_value(frame).map_err(invalid)?,
    )?;
    envelope.expiry_utc = Some(ProtocolTimestamp::from_utc(
        eew_domain::UtcTimestamp::from_unix_nanos(frame.expiry_unix_nanos).map_err(invalid)?,
    ));
    envelope.status_reason = reason.map(str::to_owned);
    envelope.validate().map_err(invalid)?;
    Ok(envelope)
}
