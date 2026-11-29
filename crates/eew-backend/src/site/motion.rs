//! One bounded, recoverable point-reference product per private saved site.
use crate::{BackendError, identity};
mod envelope;
use eew_products::{
    direct_motion::{self, DirectMotionNowcast, MotionMeasure},
    geometry::GeoPoint,
    site_motion::{
        self, LocationTreatment, MotionTrack, NominalSiteMotion, PointResult, ReferenceState,
        TrackUnavailable,
    },
    source_intensity::{self, SourceIntensityField},
    source_prediction::{self, Measure, SourcePredictionField},
};
use eew_protocol::{
    Lifecycle, LineageKind, MonitoredSite, Operation, ProducerIdentity, ProductEnvelope,
    ProductKind, ProductStore, ProtocolTimestamp, Revision, Sha256Hex,
};
use sha2::{Digest, Sha256};

enum Input {
    Source(Box<SourcePredictionField>),
    Mmi(Box<SourceIntensityField>),
    Direct(Box<DirectMotionNowcast>),
}
struct Parent<'a> {
    envelope: &'a ProductEnvelope,
    input: Option<Input>,
    hash: String,
}

/// Decode once for the entire site set, then evaluate original operators at
/// nominal surface coordinates. Allocation and total publication are bounded.
pub(crate) fn products(
    store: &ProductStore,
    sites: &[&MonitoredSite],
    producer: &ProducerIdentity,
    now: ProtocolTimestamp,
    position: u64,
    byte_budget: usize,
    envelope_config: Option<&eew_products::motion_envelope::EnvelopeConfig>,
) -> Result<Vec<(Operation, ProductEnvelope)>, BackendError> {
    if sites.is_empty() {
        return Ok(Vec::new());
    }
    if let Some(config) = envelope_config {
        config.validate().map_err(error)?;
    }
    let (count, parents) = parents(store, now, false)?;
    let per_site_budget = byte_budget / sites.len();
    let mut outputs = Vec::new();
    for site in sites {
        let point_budget = if envelope_config.is_some() {
            per_site_budget / 2
        } else {
            per_site_budget
        };
        let point = product(
            store,
            site,
            producer,
            now,
            position,
            count,
            &parents,
            point_budget,
        )?;
        let id = identity(&format!("site-motion/{}", site.site_id))?;
        let reference = point.as_ref().or_else(|| store.get(&id));
        if let (Some(config), Some(reference)) = (envelope_config, reference)
            && let Some(child) = envelope::product(
                store,
                reference,
                &parents,
                config,
                now,
                position,
                per_site_budget.saturating_sub(serde_json::to_vec(reference).map_err(error)?.len()),
            )?
        {
            outputs.push((Operation::Upsert, child));
        }
        if let Some(point) = point {
            outputs.push((Operation::Upsert, point));
        }
    }
    // Parent before child in the same journal/delta.
    outputs.sort_by_key(|(_, e)| e.payload_schema_version != site_motion::SCHEMA);
    Ok(outputs)
}

pub(super) fn recorded_direct_product(
    store: &ProductStore,
    site: &MonitoredSite,
    producer: &ProducerIdentity,
    now: ProtocolTimestamp,
    position: u64,
    byte_budget: usize,
) -> Result<Option<ProductEnvelope>, BackendError> {
    let (count, parents) = parents(store, now, true)?;
    product(
        store,
        site,
        producer,
        now,
        position,
        count,
        &parents,
        byte_budget,
    )
}

/// Reuse the submitted-maximum operator with an already revalidated original
/// reference. Recovery does not invent reference revisions or payload hashes.
pub(crate) fn reconstructed_maximum(
    store: &ProductStore,
    reference: &ProductEnvelope,
    config: &eew_products::motion_envelope::EnvelopeConfig,
    now: ProtocolTimestamp,
    position: u64,
) -> Result<Option<ProductEnvelope>, BackendError> {
    let (_, parents) = parents(store, now, false)?;
    envelope::product(
        store,
        reference,
        &parents,
        config,
        now,
        position,
        usize::MAX,
    )
}

fn parents(
    store: &ProductStore,
    now: ProtocolTimestamp,
    recorded_direct: bool,
) -> Result<(usize, Vec<Parent<'_>>), BackendError> {
    let envelopes: Vec<_> = store
        .products()
        .into_iter()
        .filter(|e| {
            (recorded_direct && e.payload_schema_version == direct_motion::LIVE_SCHEMA)
                || matches!(
                    e.payload_schema_version.as_str(),
                    source_prediction::FIELD_SCHEMA
                        | source_intensity::FIELD_SCHEMA
                        | direct_motion::SCHEMA
                )
        })
        .filter(|e| {
            e.lifecycle.is_current()
                && e.expiry_utc
                    .is_none_or(|t| t.unix_nanos() > now.unix_nanos())
        })
        .collect();
    let count = envelopes.len();
    let parents = if count <= site_motion::MAX_TRACKS {
        envelopes
            .into_iter()
            .map(|envelope| {
                let input = decode(envelope);
                let hash = format!(
                    "{:x}",
                    Sha256::digest(serde_json::to_vec(&envelope.payload).map_err(error)?)
                );
                Ok(Parent {
                    envelope,
                    input,
                    hash,
                })
            })
            .collect::<Result<Vec<_>, BackendError>>()?
    } else {
        Vec::new()
    };
    Ok((count, parents))
}

fn decode(envelope: &ProductEnvelope) -> Option<Input> {
    match envelope.payload_schema_version.as_str() {
        source_prediction::FIELD_SCHEMA => {
            let f: SourcePredictionField = serde_json::from_value(envelope.payload.clone()).ok()?;
            (f.validate().is_ok()
                && f.source.live_timing.is_none()
                && f.product_id == envelope.product_id.as_str()
                && u64::from(f.revision) == envelope.revision.get())
            .then(|| Input::Source(Box::new(f)))
        }
        source_intensity::FIELD_SCHEMA => {
            let f: SourceIntensityField = serde_json::from_value(envelope.payload.clone()).ok()?;
            (f.validate().is_ok()
                && f.input_prediction.source.live_timing.is_none()
                && f.product_id == envelope.product_id.as_str()
                && u64::from(f.revision) == envelope.revision.get())
            .then(|| Input::Mmi(Box::new(f)))
        }
        direct_motion::SCHEMA | direct_motion::LIVE_SCHEMA => {
            let f: DirectMotionNowcast = serde_json::from_value(envelope.payload.clone()).ok()?;
            (f.validate().is_ok()
                && f.schema_version == envelope.payload_schema_version
                && f.product_id == envelope.product_id.as_str()
                && f.revision == envelope.revision.get()
                && (f.live_timing.is_none()
                    || (envelope.product_kind == ProductKind::GroundMotionGrid
                        && envelope.created_utc.unix_nanos() == f.available_at_unix_nanos
                        && f.configuration_sha256
                            == envelope.producer.configuration_sha256.to_hex()))
                && envelope
                    .expiry_utc
                    .is_some_and(|t| t.unix_nanos() == f.expiry_unix_nanos))
            .then(|| Input::Direct(Box::new(f)))
        }
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn product(
    store: &ProductStore,
    site: &MonitoredSite,
    producer: &ProducerIdentity,
    now: ProtocolTimestamp,
    position: u64,
    count: usize,
    parents: &[Parent<'_>],
    budget: usize,
) -> Result<Option<ProductEnvelope>, BackendError> {
    let id = identity(&format!("site-motion/{}", site.site_id.as_str()))?;
    let previous = store.get(&id);
    let revision = previous.map_or(Ok(Revision::FIRST), |e| {
        e.revision.next().ok_or(BackendError::StreamEpochExhausted)
    })?;
    let mut reference = NominalSiteMotion {
        schema_version: site_motion::SCHEMA.to_owned(),
        product_id: id.as_str().to_owned(),
        revision: revision.get(),
        site_id: site.site_id.as_str().to_owned(),
        site_revision: site.revision.get(),
        horizontal_coordinate_uncertainty_metres: site.horizontal_uncertainty_metres,
        location_treatment: LocationTreatment::ConditionalNominalSurfaceOnly,
        evaluated_replay_nanos: position,
        evaluated_unix_nanos: now.unix_nanos(),
        state: if !site.active {
            ReferenceState::SiteInactive
        } else if count > site_motion::MAX_TRACKS {
            ReferenceState::InputCapacityExceeded
        } else if parents.iter().any(|p| p.input.is_none()) {
            ReferenceState::InputValidationRefused
        } else if count == 0 {
            ReferenceState::NoCurrentInputs
        } else {
            ReferenceState::TracksEvaluated
        },
        parent_count: count,
        tracks: Vec::new(),
        experimental: true,
        warning_capability: false,
        qualification: site_motion::QUALIFICATION.to_owned(),
    };
    let point = GeoPoint::new(site.latitude_degrees, site.longitude_degrees, 0.0).map_err(error)?;
    if reference.state == ReferenceState::TracksEvaluated {
        for parent in parents {
            reference
                .tracks
                .push(track(parent, &point, now.unix_nanos())?);
        }
    }
    let mut output = envelope(site, producer, now, revision, &reference)?;
    if serde_json::to_vec(&output).map_err(error)?.len() > budget {
        reference.state = ReferenceState::MessageBudgetExceeded;
        reference.tracks.clear();
        output = envelope(site, producer, now, revision, &reference)?;
        // Even a refusal must fit. Leave the scientific publication running;
        // readers withhold an obsolete reference by parent/site revision/lease.
        if serde_json::to_vec(&output).map_err(error)?.len() > budget {
            return Ok(None);
        }
    }
    // Evaluation time and own revision are the only differences in a repeat
    // at the same instant. Never create a phantom journal revision on retry.
    if let Some(previous) = previous {
        let mut repeated = reference;
        repeated.revision = previous.revision.get();
        if serde_json::to_value(repeated).map_err(error)? == previous.payload {
            return Ok(None);
        }
    }
    Ok(Some(output))
}

fn envelope(
    site: &MonitoredSite,
    producer: &ProducerIdentity,
    now: ProtocolTimestamp,
    revision: Revision,
    reference: &NominalSiteMotion,
) -> Result<ProductEnvelope, BackendError> {
    reference.validate().map_err(error)?;
    let mut lineage = vec![crate::scenario::lineage(
        LineageKind::Configuration,
        &format!(
            "{}:{}",
            super::site_state_product_id(&site.site_id)?.as_str(),
            site.revision.get()
        ),
    )?];
    for track in &reference.tracks {
        let mut parent = crate::scenario::lineage(LineageKind::Product, &track.parent_product_id)?;
        parent.sha256 = Some(Sha256Hex::parse(&track.parent_payload_sha256).map_err(error)?);
        lineage.push(parent);
    }
    let mut producer = producer.clone();
    producer.component = "eew-backend/nominal-site-motion".to_owned();
    producer.configuration_sha256 = Sha256Hex::parse(&format!(
        "{:x}",
        Sha256::digest(site_motion::OPERATOR_ID.as_bytes())
    ))
    .map_err(error)?;
    let mut envelope = crate::scenario::envelope(
        &producer,
        now,
        &reference.product_id,
        ProductKind::SiteImpact,
        site_motion::SCHEMA,
        revision,
        Lifecycle::Active,
        lineage,
        serde_json::to_value(reference).map_err(error)?,
    )?;
    envelope.expiry_utc = reference
        .tracks
        .iter()
        .filter_map(|t| t.parent_expiry_unix_nanos)
        .filter(|t| *t > now.unix_nanos())
        .min()
        .map(|t| {
            eew_domain::UtcTimestamp::from_unix_nanos(t)
                .map(ProtocolTimestamp::from_utc)
                .map_err(error)
        })
        .transpose()?;
    envelope.validate().map_err(error)?;
    Ok(envelope)
}

/// Evaluate one authentic live grid with the same nominal-site operator used by replay.
pub(super) fn host_direct_track(
    envelope: &ProductEnvelope,
    point: &GeoPoint,
    now: i64,
) -> Result<(MotionTrack, Box<DirectMotionNowcast>), BackendError> {
    if envelope.payload_schema_version != direct_motion::LIVE_SCHEMA
        || !envelope.lifecycle.is_current()
    {
        return Err(error(
            "host observed input requires a current original live grid",
        ));
    }
    envelope.validate().map_err(error)?;
    let parent = Parent {
        envelope,
        input: decode(envelope),
        hash: format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&envelope.payload).map_err(error)?)
        ),
    };
    let result = track(&parent, point, now)?;
    let Some(Input::Direct(frame)) = parent.input else {
        return Err(error("invalid original direct-motion grid"));
    };
    Ok((result, frame))
}

fn track(parent: &Parent<'_>, point: &GeoPoint, now: i64) -> Result<MotionTrack, BackendError> {
    let e = parent.envelope;
    let expiry = e.expiry_utc.map(|t| t.unix_nanos());
    let unavailable = if !e.lifecycle.is_current() {
        Some(TrackUnavailable::ParentNotCurrent)
    } else if e.effective_utc.unix_nanos() > now {
        Some(TrackUnavailable::ParentNotYetAvailable)
    } else if expiry.is_none() {
        Some(TrackUnavailable::ParentLeaseUnavailable)
    } else if expiry.is_some_and(|t| t <= now) {
        Some(TrackUnavailable::ParentExpired)
    } else {
        None
    };
    let (measure, units, basis, config, computation) = match &parent.input {
        Some(Input::Source(f)) => (
            f.measure,
            f.units.clone(),
            format!(
                "{}; {}; {}",
                source_prediction::MODEL_ID,
                f.component,
                source_prediction::FIELD_QUALIFICATION
            ),
            f.configuration_sha256.clone(),
            unavailable.map_or_else(
                || {
                    eew_source::ground_motion::predict_point(&f.config, &f.source, point, f.measure)
                        .map(|cell| PointResult::SourceMotion { cell })
                        .map_err(error)
                },
                |reason| Ok(PointResult::Unavailable { reason }),
            ),
        ),
        Some(Input::Mmi(f)) => (
            f.input_prediction.measure,
            "MMI".to_owned(),
            source_intensity::QUALIFICATION.to_owned(),
            f.configuration_sha256.clone(),
            unavailable.map_or_else(
                || {
                    let cell = eew_source::ground_motion::predict_point(
                        &f.input_prediction.config,
                        &f.input_prediction.source,
                        point,
                        f.input_prediction.measure,
                    )
                    .map_err(error)?;
                    source_intensity::convert_point_cell(
                        &f.input_prediction.source,
                        f.input_prediction.measure,
                        &cell,
                    )
                    .map(|cell| PointResult::SourceMmi { cell })
                    .map_err(error)
                },
                |reason| Ok(PointResult::Unavailable { reason }),
            ),
        ),
        Some(Input::Direct(f)) => (
            match f.measure {
                MotionMeasure::Pga => Measure::Pga,
                MotionMeasure::Pgv => Measure::Pgv,
            },
            f.measure.units().to_owned(),
            direct_motion::QUALIFICATION.to_owned(),
            f.configuration_sha256.clone(),
            unavailable.map_or_else(
                || {
                    let mut cells = direct_motion::compute_points(
                        &f.config,
                        f.measure,
                        now,
                        &f.inputs,
                        f.include_mmi,
                        std::slice::from_ref(point),
                    )
                    .map_err(error)?;
                    Ok(PointResult::DirectMotion {
                        cell: cells.remove(0),
                    })
                },
                |reason| Ok(PointResult::Unavailable { reason }),
            ),
        ),
        None => return Err(error("original parent validation failed")),
    };
    Ok(MotionTrack {
        parent_product_id: e.product_id.as_str().to_owned(),
        parent_revision: e.revision.get(),
        parent_payload_sha256: parent.hash.clone(),
        parent_schema: e.payload_schema_version.clone(),
        parent_expiry_unix_nanos: expiry,
        measure,
        units,
        basis,
        parent_configuration_sha256: config,
        result: computation.unwrap_or(PointResult::Unavailable {
            reason: TrackUnavailable::CalculationRefused,
        }),
    })
}

/// Reuse the original nominal-site operator at the original field clock for a
/// separately labelled later review. It never enters the current parent store.
pub(crate) fn original_track(
    envelope: &ProductEnvelope,
    site: &MonitoredSite,
) -> Result<MotionTrack, BackendError> {
    envelope.validate().map_err(error)?;
    let parent = Parent {
        envelope,
        input: decode(envelope),
        hash: format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&envelope.payload).map_err(error)?)
        ),
    };
    let point = GeoPoint::new(site.latitude_degrees, site.longitude_degrees, 0.0).map_err(error)?;
    track(&parent, &point, envelope.created_utc.unix_nanos())
}
fn error(e: impl std::fmt::Display) -> BackendError {
    super::SiteRegistryError::Projection {
        reason: e.to_string(),
    }
    .into()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::test_support::{origin, producer};
    use eew_products::{
        grid::Grid,
        source::{LifecycleState, MagnitudeEstimate, SourceGeometry},
        source_v2::{OriginTimeEstimate, SourceRevisionV2},
    };
    use eew_protocol::{
        LocationSource, MonitoredSiteDraft, RevisionJournal, SitePersistencePolicy,
        SitePrivacyPolicy,
    };

    pub(crate) fn instant(offset: i64) -> ProtocolTimestamp {
        ProtocolTimestamp::from_utc(
            eew_domain::UtcTimestamp::from_unix_nanos(origin().unix_nanos() + offset).unwrap(),
        )
    }
    pub(crate) fn authored_parents() -> Vec<ProductEnvelope> {
        let config = source_prediction::FieldConfig {
            model_id: source_prediction::MODEL_ID.to_owned(),
            grid: Grid::new("authored", 34.0, 35.0, -118.0, -117.0, 2, 2).unwrap(),
            region: source_prediction::Region::WesternNorthAmericaActiveShallowCrust,
            fault_style: source_prediction::FaultStyle::Unspecified,
            distance_basis: source_prediction::DistanceBasis::PointSurfaceProjectionScenario,
            reference_site: source_prediction::ReferenceSiteScenario {
                vs30_mps: 760.0,
                label: "authored uniform rock".to_owned(),
            },
            selected_sa_periods_s: vec![],
        };
        let source = SourceRevisionV2 {
            live_timing: None,
            schema_version: SourceRevisionV2::SCHEMA.to_owned(),
            product_id: "source.authored".to_owned(),
            revision: 1,
            geometry: SourceGeometry::PointSource {
                hypocenter: GeoPoint::new(34.5, -117.5, 10.0).unwrap(),
            },
            effective_time_s: 2.0,
            generated_time_s: 2.0,
            origin_time: OriginTimeEstimate {
                nominal_s: 0.0,
                earliest_s: None,
                latest_s: None,
            },
            horizontal_uncertainty_km: None,
            depth_uncertainty_km: None,
            magnitude: MagnitudeEstimate::ProvisionalUncalibrated {
                value: 6.0,
                scale: "Mw".to_owned(),
                uncertainty: None,
            },
            lifecycle: LifecycleState::Growing,
            evidence_class: "synthetic_fault_injection".to_owned(),
            supersedes_revision: None,
            expiry_time_s: Some(10.0),
            model_hashes: vec![],
            input_observation_ids: vec![],
            qualification: "authored Mw fixture; no natural inference".to_owned(),
        };
        let hash = format!("{:x}", Sha256::digest(serde_json::to_vec(&source).unwrap()));
        let mut output = Vec::new();
        for measure in config.measures() {
            let field = eew_source::ground_motion::predict_field(
                &config,
                &source,
                &hash,
                &"a".repeat(64),
                measure,
            )
            .unwrap();
            let field_hash = format!(
                "{:x}",
                Sha256::digest(serde_json::to_vec(&serde_json::to_value(&field).unwrap()).unwrap())
            );
            let mmi = SourceIntensityField::from_prediction(
                field.clone(),
                field_hash,
                "b".repeat(64),
                source_intensity::FieldConfig {
                    component_model_id: source_intensity::COMPONENT_MODEL_ID.to_owned(),
                    gmice_model_id: eew_products::intensity::WORDEN_BILINEAR_ID.to_owned(),
                    region: source_intensity::Region::California,
                    distance_basis:
                        source_intensity::DistanceBasis::PointHypocentralRuptureScenario,
                },
            )
            .unwrap();
            for (id, schema, payload) in [
                (
                    field.product_id.clone(),
                    source_prediction::FIELD_SCHEMA,
                    serde_json::to_value(&field).unwrap(),
                ),
                (
                    mmi.product_id.clone(),
                    source_intensity::FIELD_SCHEMA,
                    serde_json::to_value(&mmi).unwrap(),
                ),
            ] {
                let mut envelope = crate::scenario::envelope(
                    &producer(),
                    instant(2_000_000_000),
                    &id,
                    ProductKind::GroundMotionGrid,
                    schema,
                    Revision::FIRST,
                    Lifecycle::Active,
                    vec![],
                    payload,
                )
                .unwrap();
                envelope.expiry_utc = Some(instant(10_000_000_000));
                output.push(envelope);
            }
        }
        output
    }
    pub(crate) fn store() -> ProductStore {
        ProductStore::new(
            RevisionJournal::new(
                identity("service.test").unwrap(),
                identity("epoch.test").unwrap(),
                1000,
            )
            .unwrap(),
        )
    }
    pub(crate) fn site() -> MonitoredSite {
        super::super::SiteRegistry::ephemeral(1)
            .unwrap()
            .create(
                MonitoredSiteDraft {
                    label: "private fixture".to_owned(),
                    latitude_degrees: 34.5,
                    longitude_degrees: -117.5,
                    elevation_metres: Some(200.0),
                    horizontal_uncertainty_metres: 25.0,
                    location_source: LocationSource::Manual,
                    location_provider: None,
                    acquired_utc: origin(),
                    persistence: SitePersistencePolicy::SessionOnly,
                    privacy: SitePrivacyPolicy::PrivateLocalExact,
                    active: true,
                    local_decision_profile_id: None,
                },
                origin(),
            )
            .unwrap()
    }
    use eew_domain::UtcTimestamp;
    use eew_products::ground_motion_v2::{
        MotionInput, MotionMeasurement, MotionPeaks, STATION_MOTION_SCHEMA,
    };
    fn envelope_motion(amplitude: f64) -> eew_products::ground_motion_v2::StationMotionObservation {
        let measurement = |units: &str| MotionMeasurement {
            units: units.to_owned(),
            peaks: Some(MotionPeaks {
                z_up: 10.0 * amplitude,
                north: amplitude / 2.0,
                east: amplitude,
                horizontal_vector: amplitude.hypot(amplitude / 2.0),
                three_component_vector: (10.0 * amplitude).hypot(amplitude.hypot(amplitude / 2.0)),
            }),
            unavailable_reason: None,
            valid_grid_start_utc: Some(
                UtcTimestamp::from_unix_nanos(instant(1_980_000_000).unix_nanos()).unwrap(),
            ),
            valid_grid_end_exclusive_utc: Some(
                UtcTimestamp::from_unix_nanos(instant(2_000_000_000).unix_nanos()).unwrap(),
            ),
            valid_sample_count: 1,
            method: "authored_fixture".to_owned(),
            conversion_delay_nanos: 0,
            conversion_history_samples: 1,
            coefficient_bits_sha256: None,
            sigma_ln: None,
            uncertainty_basis: None,
        };
        eew_products::ground_motion_v2::StationMotionObservation {
            schema_version: STATION_MOTION_SCHEMA.to_owned(),
            observation_id: "motion.fixture".to_owned(),
            station_id: "XF.FIXTURE.00".to_owned(),
            component_group: "HH".to_owned(),
            location: Some(eew_products::geometry::GeoPoint::new(34.5, -117.5, 0.0).unwrap()),
            waveform_provider: "authored".to_owned(),
            waveform_endpoint: "authored".to_owned(),
            evidence_class: "synthetic_fault_injection".to_owned(),
            causality: eew_products::ground_motion::Causality::Causal,
            session_start_utc: UtcTimestamp::from_unix_nanos(instant(0).unix_nanos()).unwrap(),
            available_at_utc: UtcTimestamp::from_unix_nanos(instant(2_000_000_000).unix_nanos())
                .unwrap(),
            input_unit: Some("M/S**2".to_owned()),
            pga: measurement("m/s^2"),
            pgv: measurement("m/s"),
            inputs: ["Z", "N", "E"]
                .map(|component| MotionInput {
                    canonical_source: format!("fixture.{component}"),
                    metadata_snapshot_sha256: "a".repeat(64),
                    metadata_epoch_sha256: "b".repeat(64),
                    response_sha256: "c".repeat(64),
                    resampled_values_sha256: "d".repeat(64),
                })
                .to_vec(),
            pipeline_identity: "authored".to_owned(),
            pipeline_configuration_sha256: "e".repeat(64),
            sample_rate_hz: 50,
            passband_hz: [0.5, 20.0],
            core_signal_group_delay_nanos: Some(0),
            instrument_residual_delay_nanos: None,
            source_clock_accuracy: "unknown".to_owned(),
            quality: "authored".to_owned(),
            amplitude_recommendation: "include".to_owned(),
            clipped: None,
            conversion_reset: None,
            experimental: true,
            warning_capability: false,
            qualification: "authored numerical fixture".to_owned(),
        }
    }

    fn envelope_config() -> eew_products::motion_envelope::EnvelopeConfig {
        eew_products::motion_envelope::EnvelopeConfig {
            policy_id: eew_products::motion_envelope::POLICY_ID.to_owned(),
            conversion: source_intensity::FieldConfig {
                component_model_id: source_intensity::COMPONENT_MODEL_ID.to_owned(),
                gmice_model_id: eew_products::intensity::WORDEN_BILINEAR_ID.to_owned(),
                region: source_intensity::Region::California,
                distance_basis: source_intensity::DistanceBasis::PointHypocentralRuptureScenario,
            },
            include_mmi: true,
            maximum_pairs: 128,
        }
    }
    pub(crate) fn direct_parent(amplitude: f64) -> ProductEnvelope {
        use eew_products::direct_motion::{self, MotionMeasure, NowcastConfig, NowcastInput};
        let config = NowcastConfig {
            grid: Grid::new("authored", 34.0, 35.0, -118.0, -117.0, 2, 2).unwrap(),
            radius_km: 60.0,
            decay_exponent: 1.2,
            extrapolation_radius_km: 10.0,
            maximum_data_age_nanos: 10_000_000_000,
        };
        let inputs = vec![NowcastInput {
            site_id: "XF.FIXTURE".to_owned(),
            motion: envelope_motion(amplitude),
            revision: 1,
            payload_sha256: "f".repeat(64),
            expiry_unix_nanos: instant(10_000_000_000).unix_nanos(),
        }];
        let frame = DirectMotionNowcast {
            live_timing: None,
            schema_version: direct_motion::SCHEMA.to_owned(),
            product_id: "direct.authored".to_owned(),
            revision: 1,
            model_id: direct_motion::MODEL_ID.to_owned(),
            configuration_sha256: "a".repeat(64),
            cells: direct_motion::compute_cells(
                &config,
                MotionMeasure::Pga,
                instant(2_000_000_000).unix_nanos(),
                &inputs,
                true,
            )
            .unwrap(),
            config,
            measure: MotionMeasure::Pga,
            session_start_unix_nanos: instant(0).unix_nanos(),
            available_at_unix_nanos: instant(2_000_000_000).unix_nanos(),
            expiry_unix_nanos: instant(10_000_000_000).unix_nanos(),
            inputs,
            include_mmi: true,
            mmi_coefficient_bits_sha256: Some(
                eew_products::intensity::WORDEN_BILINEAR_COEFFICIENT_BITS_SHA256.to_owned(),
            ),
            experimental: true,
            warning_capability: false,
            qualification: direct_motion::QUALIFICATION.to_owned(),
        };
        frame.validate().unwrap();
        let mut e = crate::scenario::envelope(
            &producer(),
            instant(2_000_000_000),
            &frame.product_id,
            ProductKind::GroundMotionGrid,
            direct_motion::SCHEMA,
            Revision::FIRST,
            Lifecycle::Active,
            vec![],
            serde_json::to_value(&frame).unwrap(),
        )
        .unwrap();
        e.expiry_utc = Some(instant(10_000_000_000));
        e
    }
    #[test]
    fn submitted_envelope_keeps_all_hypotheses_zero_missing_originals_and_leases() {
        use eew_products::motion_envelope::{
            Dominance, EnvelopeState, NominalMotionEnvelope, SourceUse,
        };
        let site = site();
        let config = envelope_config();
        for (amplitude, expected) in [
            (0.0, Dominance::Source),
            (0.01, Dominance::Source),
            (100.0, Dominance::Direct),
        ] {
            let mut store = store();
            let mut parents = authored_parents();
            let mut second = parents[0].clone();
            second.product_id = identity("second.source").unwrap();
            second.payload["product_id"] = serde_json::json!(second.product_id.as_str());
            parents.push(second);
            parents.push(direct_parent(amplitude));
            for parent in &parents {
                store.apply(Operation::Upsert, parent.clone()).unwrap();
            }
            let output = products(
                &store,
                &[&site],
                &producer(),
                instant(2_000_000_000),
                2_000_000_000,
                1_048_576,
                Some(&config),
            )
            .unwrap();
            assert_eq!(output.len(), 2);
            assert_eq!(output[0].1.payload_schema_version, site_motion::SCHEMA);
            let e: NominalMotionEnvelope =
                serde_json::from_value(output[1].1.payload.clone()).unwrap();
            e.validate().unwrap();
            assert_eq!(e.state, EnvelopeState::Evaluated);
            assert_eq!(e.pairs.len(), 3);
            assert_eq!(e.pairs[0].result.dominance, expected);
            assert_eq!(e.pairs[1].result.dominance, expected);
            assert_eq!(e.pairs[2].result.dominance, Dominance::SourceOnly);
            assert_eq!(e.pairs[0].direct_value_si, Some(amplitude));
            assert_eq!(e.pairs[0].source_use, SourceUse::Converted);
            assert_eq!(
                e.pairs[0].conflicts,
                eew_products::motion_envelope::CONFLICTS
            );
            assert_eq!(output[0].1.expiry_utc, output[1].1.expiry_utc);
            assert_eq!(
                e.reference_payload_sha256,
                format!(
                    "{:x}",
                    Sha256::digest(serde_json::to_vec(&output[0].1.payload).unwrap())
                )
            );
            for (op, item) in output {
                store.apply(op, item).unwrap();
            }
            assert!(
                products(
                    &store,
                    &[&site],
                    &producer(),
                    instant(2_000_000_000),
                    2_000_000_000,
                    1_048_576,
                    Some(&config)
                )
                .unwrap()
                .is_empty()
            );
            let expired = products(
                &store,
                &[&site],
                &producer(),
                instant(10_000_000_000),
                10_000_000_000,
                1_048_576,
                Some(&config),
            )
            .unwrap();
            assert_eq!(expired[1].1.payload["state"], "reference_unavailable");
            assert_eq!(expired[1].1.payload["pairs"], serde_json::json!([]));
            for parent in &parents {
                assert_eq!(store.get(&parent.product_id), Some(parent));
            }
            let mut bounded = config.clone();
            bounded.maximum_pairs = 1;
            let output = products(
                &store,
                &[&site],
                &producer(),
                instant(2_000_000_000),
                2_000_000_000,
                1_048_576,
                Some(&bounded),
            )
            .unwrap();
            let refused = output
                .iter()
                .find(|(_, e)| e.payload_schema_version == eew_products::motion_envelope::SCHEMA)
                .unwrap();
            assert_eq!(refused.1.payload["state"], "pair_capacity_exceeded");
            assert_eq!(refused.1.payload["pairs"], serde_json::json!([]));
        }
        let mut store = store();
        store.apply(Operation::Upsert, direct_parent(0.0)).unwrap();
        let output = products(
            &store,
            &[&site],
            &producer(),
            instant(2_000_000_000),
            2_000_000_000,
            1_048_576,
            Some(&config),
        )
        .unwrap();
        let e: NominalMotionEnvelope = serde_json::from_value(output[1].1.payload.clone()).unwrap();
        assert_eq!(e.pairs[0].result.dominance, Dominance::DirectOnly);
        assert_eq!(e.pairs[0].result.value_si, Some(0.0));
        assert!(e.pairs[0].result.mmi.is_none());
        let output = products(
            &store,
            &[&site],
            &producer(),
            instant(3_000_000_000),
            3_000_000_000,
            2400,
            Some(&config),
        )
        .unwrap();
        assert!(
            output
                .iter()
                .all(|(_, e)| serde_json::to_vec(e).unwrap().len() <= 2400)
        );
    }
    #[test]
    fn submitted_source_conversion_refuses_ml_lower_bound_wrong_measure_and_withdrawal() {
        let original = authored_parents().remove(0);
        let field: SourcePredictionField = serde_json::from_value(original.payload).unwrap();
        let point = GeoPoint::new(34.5, -117.5, 0.0).unwrap();
        let cell = eew_source::ground_motion::predict_point(
            &field.config,
            &field.source,
            &point,
            field.measure,
        )
        .unwrap();
        let convert = |s: &SourceRevisionV2, m| {
            eew_source::motion_envelope::source_larger_horizontal(m, s, &cell)
        };
        assert!(convert(&field.source, field.measure).unwrap().is_some());
        assert!(convert(&field.source, source_prediction::Measure::Pgv).is_err());
        for scale in ["ML", "Mw_lower_bound"] {
            let mut s = field.source.clone();
            s.magnitude = MagnitudeEstimate::ProvisionalUncalibrated {
                value: 6.0,
                scale: scale.to_owned(),
                uncertainty: None,
            };
            assert!(convert(&s, field.measure).is_err());
        }
        let mut s = field.source.clone();
        s.lifecycle = LifecycleState::Cancelled;
        assert!(convert(&s, field.measure).is_err());
    }
    #[test]
    fn nominal_replay_refuses_intensity_with_live_source_timing() {
        use eew_domain::MonotonicTimestamp;
        use eew_products::source_v2::{LIVE_CLOCK_BASIS, LiveSourceTiming};

        let mut envelope = authored_parents()
            .into_iter()
            .find(|e| e.payload_schema_version == source_intensity::FIELD_SCHEMA)
            .unwrap();
        let mut field: SourceIntensityField = serde_json::from_value(envelope.payload).unwrap();
        let source = &mut field.input_prediction.source;
        let published = instant(2_000_000_000).utc();
        source.schema_version = SourceRevisionV2::LIVE_SCHEMA.to_owned();
        source.live_timing = Some(LiveSourceTiming {
            fitting_performed: true,
            session_start_utc: origin().utc(),
            fitting_started_utc: published,
            fitting_started_monotonic: MonotonicTimestamp::from_nanos(8),
            fitting_completed_utc: published,
            fitting_completed_monotonic: MonotonicTimestamp::from_nanos(9),
            published_utc: published,
            published_monotonic: MonotonicTimestamp::from_nanos(10),
            expiry_monotonic: MonotonicTimestamp::from_nanos(8_000_000_010),
            clock_basis: LIVE_CLOCK_BASIS.to_owned(),
            data_age_qualified: false,
        });
        field.input_prediction.source_payload_sha256 = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&serde_json::to_value(source).unwrap()).unwrap())
        );
        field.input_prediction_payload_sha256 = format!(
            "{:x}",
            Sha256::digest(
                serde_json::to_vec(&serde_json::to_value(&field.input_prediction).unwrap())
                    .unwrap()
            )
        );
        field.validate().unwrap();
        envelope.payload = serde_json::to_value(field).unwrap();

        let mut store = store();
        store.apply(Operation::Upsert, envelope).unwrap();
        let outputs = products(
            &store,
            &[&site()],
            &producer(),
            instant(3_000_000_000),
            3_000_000_000,
            1_048_576,
            None,
        )
        .unwrap();
        let reference: NominalSiteMotion =
            serde_json::from_value(outputs[0].1.payload.clone()).unwrap();
        assert_eq!(reference.state, ReferenceState::InputValidationRefused);
        assert!(reference.tracks.is_empty());
    }

    #[test]
    fn nominal_site_original_inputs_leases_identity_and_privacy_are_preserved() {
        let mut store = store();
        let site = site();
        let originals = authored_parents();
        for parent in &originals {
            store.apply(Operation::Upsert, parent.clone()).unwrap();
        }
        let outputs = products(
            &store,
            &[&site],
            &producer(),
            instant(2_000_000_000),
            2_000_000_000,
            1_048_576,
            None,
        )
        .unwrap();
        assert_eq!(outputs.len(), 1);
        let envelope = &outputs[0].1;
        let p: NominalSiteMotion = serde_json::from_value(envelope.payload.clone()).unwrap();
        assert_eq!(p.state, ReferenceState::TracksEvaluated);
        assert_eq!(p.tracks.len(), 4);
        assert_eq!(envelope.expiry_utc, Some(instant(10_000_000_000)));
        for track in &p.tracks {
            let parent = originals
                .iter()
                .find(|e| e.product_id.as_str() == track.parent_product_id)
                .unwrap();
            assert_eq!(
                track.parent_payload_sha256,
                format!(
                    "{:x}",
                    Sha256::digest(serde_json::to_vec(&parent.payload).unwrap())
                )
            );
            match &track.result {
                PointResult::SourceMotion { cell } => {
                    assert_eq!(cell.point_surface_projection_distance_km, Some(0.0));
                    assert!(cell.prediction.as_ref().unwrap().median_si > 0.0);
                }
                PointResult::SourceMmi { cell } => {
                    assert_eq!(cell.point_hypocentral_rupture_distance_km, Some(10.0));
                    assert!(cell.estimate.is_some());
                    assert!(cell.total_sigma_mmi.is_none());
                }
                _ => assert!(matches!(
                    track.result,
                    PointResult::SourceMotion { .. } | PointResult::SourceMmi { .. }
                )),
            }
        }
        let wire = serde_json::to_string(envelope).unwrap();
        for private in [
            "private fixture",
            "\"latitude",
            "\"longitude",
            "\"elevation",
        ] {
            assert!(!wire.contains(private), "{private}");
        }
        store.apply(Operation::Upsert, envelope.clone()).unwrap();
        assert!(
            products(
                &store,
                &[&site],
                &producer(),
                instant(2_000_000_000),
                2_000_000_000,
                1_048_576,
                None
            )
            .unwrap()
            .is_empty()
        );
        let expired = products(
            &store,
            &[&site],
            &producer(),
            instant(10_000_000_000),
            10_000_000_000,
            1_048_576,
            None,
        )
        .unwrap();
        let p: NominalSiteMotion = serde_json::from_value(expired[0].1.payload.clone()).unwrap();
        assert_eq!(p.state, ReferenceState::NoCurrentInputs);
        assert!(p.tracks.is_empty());
        assert_eq!(p.revision, 2);
        for parent in &originals {
            assert_eq!(store.get(&parent.product_id).unwrap(), parent);
        }
        // A maximum-length valid parent ID still fits the lineage contract;
        // its revision remains explicit in the track alongside the raw hash.
        let mut longest = originals[0].clone();
        let long_id = "a".repeat(eew_protocol::MAX_IDENTIFIER_BYTES);
        longest.product_id = identity(&long_id).unwrap();
        longest.payload["product_id"] = serde_json::json!(long_id);
        let mut long_store = super::tests::store();
        long_store.apply(Operation::Upsert, longest).unwrap();
        assert_eq!(
            products(
                &long_store,
                &[&site],
                &producer(),
                instant(2_000_000_000),
                2_000_000_000,
                1_048_576,
                None
            )
            .unwrap()
            .len(),
            1
        );
        let future = products(
            &store,
            &[&site],
            &producer(),
            instant(0),
            0,
            1_048_576,
            None,
        )
        .unwrap();
        let p: NominalSiteMotion = serde_json::from_value(future[0].1.payload.clone()).unwrap();
        assert!(p.tracks.iter().all(|t| t.result
            == PointResult::Unavailable {
                reason: TrackUnavailable::ParentNotYetAvailable
            }));
    }
    #[test]
    fn nominal_site_bounds_inactive_and_invalid_parents_withhold_numbers() {
        let mut store = store();
        let mut site = site();
        let empty = products(
            &store,
            &[&site],
            &producer(),
            instant(0),
            0,
            1_048_576,
            None,
        )
        .unwrap();
        assert_eq!(empty[0].1.payload["state"], "no_current_inputs");
        for parent in authored_parents() {
            store.apply(Operation::Upsert, parent).unwrap();
        }
        let bounded = products(
            &store,
            &[&site],
            &producer(),
            instant(2_000_000_000),
            2_000_000_000,
            2400,
            None,
        )
        .unwrap();
        assert_eq!(bounded[0].1.payload["state"], "message_budget_exceeded");
        assert_eq!(bounded[0].1.payload["tracks"], serde_json::json!([]));
        site.active = false;
        let inactive = products(
            &store,
            &[&site],
            &producer(),
            instant(2_000_000_000),
            2_000_000_000,
            1_048_576,
            None,
        )
        .unwrap();
        assert_eq!(inactive[0].1.payload["state"], "site_inactive");
        site.active = true;
        let mut bad = authored_parents().remove(0);
        bad.product_id = identity("malformed.parent").unwrap();
        store.apply(Operation::Upsert, bad).unwrap();
        let refused = products(
            &store,
            &[&site],
            &producer(),
            instant(2_000_000_000),
            2_000_000_000,
            1_048_576,
            None,
        )
        .unwrap();
        assert_eq!(refused[0].1.payload["state"], "input_validation_refused");
        for n in 0..site_motion::MAX_TRACKS {
            let mut p = authored_parents().remove(0);
            p.product_id = identity(&format!("excess.{n}")).unwrap();
            store.apply(Operation::Upsert, p).unwrap();
        }
        let capacity = products(
            &store,
            &[&site],
            &producer(),
            instant(2_000_000_000),
            2_000_000_000,
            1_048_576,
            None,
        )
        .unwrap();
        assert_eq!(capacity[0].1.payload["state"], "input_capacity_exceeded");
    }

    #[test]
    fn nominal_point_conversion_refuses_native_ml_and_wrong_measure() {
        let parent = authored_parents().remove(0);
        let f: SourcePredictionField = serde_json::from_value(parent.payload).unwrap();
        let mut source = f.source.clone();
        source.magnitude = MagnitudeEstimate::ProvisionalUncalibrated {
            value: 6.0,
            scale: "ML_hutton_boore1987_development".to_owned(),
            uncertainty: None,
        };
        assert!(source_intensity::convert_point_cell(&source, f.measure, &f.cells[0]).is_err());
        assert!(
            source_intensity::convert_point_cell(&f.source, Measure::Pgv, &f.cells[0]).is_err()
        );
        source.magnitude = MagnitudeEstimate::ProvisionalUncalibrated {
            value: 9.0,
            scale: "Mw".to_owned(),
            uncertainty: None,
        };
        assert!(source_intensity::convert_point_cell(&source, f.measure, &f.cells[0]).is_err());
    }

    #[test]
    #[ignore = "requires retained private development fields and independent point reference"]
    fn retained_natural_nominal_site_references_match_independent_operator()
    -> Result<(), Box<dyn std::error::Error>> {
        let source_path = std::env::var("EEW_NOMINAL_SITE_CASES")?;
        let source_bytes = std::fs::read(source_path)?;
        let raw: serde_json::Value = serde_json::from_slice(&source_bytes)?;
        let expected: serde_json::Value = serde_json::from_slice(&std::fs::read(std::env::var(
            "EEW_NOMINAL_SITE_REFERENCE",
        )?)?)?;
        let source_sha = format!("{:x}", Sha256::digest(&source_bytes));
        assert_eq!(expected["source_sha256"], source_sha);
        let envelope_policy = std::env::var("EEW_NOMINAL_ENVELOPE")
            .ok()
            .map(|_| envelope_config());
        let policy_preview = std::env::var("EEW_NOMINAL_SITE_POLICY").is_ok();
        let signed_transport = std::env::var("EEW_NOMINAL_SITE_SIGNED").is_ok();
        let mut signed_snapshots = 0;
        let mut policy_rows = 0;
        let mut reconstructed_policies = 0;
        let mut original_evaluation_histories = 0;
        let mut reviewed_reference_subsets = 0;
        let mut review_max_si_difference = 0.0_f64;
        let mut records = 0;
        let mut lookups = 0;
        let mut supported = 0;
        let mut max_difference = [0.0_f64; 3];
        for context in raw["contexts"].as_array().ok_or("contexts")? {
            for record in context["records"].as_array().ok_or("records")? {
                let envelope: ProductEnvelope = serde_json::from_value(record["envelope"].clone())?;
                let frame: DirectMotionNowcast = serde_json::from_value(envelope.payload.clone())?;
                let reference = expected["cases"]
                    .as_array()
                    .ok_or("expected cases")?
                    .iter()
                    .find(|r| {
                        r["context"] == context["context"]
                            && r["original_ordinal"] == record["original_ordinal"]
                    })
                    .ok_or("matched case")?;
                let mut store = store();
                store.apply(Operation::Upsert, envelope.clone())?;
                let now = ProtocolTimestamp::from_utc(eew_domain::UtcTimestamp::from_unix_nanos(
                    frame.available_at_unix_nanos,
                )?);
                let points = reference["points"].as_array().ok_or("points")?;
                let sites = points
                    .iter()
                    .enumerate()
                    .map(|(index, p)| {
                        let mut target = site();
                        target.site_id = identity(&format!("site.nominal.{index}"))?;
                        target.latitude_degrees =
                            p["latitude"].as_f64().ok_or_else(|| error("latitude"))?;
                        target.longitude_degrees =
                            p["longitude"].as_f64().ok_or_else(|| error("longitude"))?;
                        Ok(target)
                    })
                    .collect::<Result<Vec<_>, BackendError>>()?;
                if std::env::var("EEW_POST_EVENT_SITE_REVIEW").is_ok() {
                    let scheduled = [crate::scenario::ScheduledProduct {
                        at_ns: record["at_ns"].as_u64().ok_or("position")?,
                        operation: Operation::Upsert,
                        envelope: envelope.clone(),
                    }];
                    let child = crate::site::review::product(
                        "retained-development-reference-subset",
                        eew_domain::EvidenceClass::HistoricalScientificReplay,
                        frame.session_start_unix_nanos,
                        frame.available_at_unix_nanos,
                        &scheduled,
                        &sites.iter().collect::<Vec<_>>(),
                        None,
                        &producer(),
                        now,
                        16_777_216,
                    )?
                    .ok_or("reference subset review")?;
                    let review = crate::site::review::Review::from_envelope(&child)?;
                    assert_eq!(review.native_windows, 1);
                    for (site, point) in review.sites.iter().zip(points) {
                        let value = site.tracks[0]
                            .peak
                            .as_ref()
                            .and_then(|p| crate::site::review::value(&p.track));
                        let expected = point["expected"]["value_si"].as_f64();
                        assert_eq!(value.is_some(), expected.is_some());
                        if let (Some(value), Some(expected)) = (value, expected) {
                            let difference = (value - expected).abs();
                            review_max_si_difference = review_max_si_difference.max(difference);
                            assert!(difference <= 2e-12 * expected.abs().max(1e-300));
                        }
                    }
                    reviewed_reference_subsets += 1;
                }
                let products = products(
                    &store,
                    &sites.iter().collect::<Vec<_>>(),
                    &producer(),
                    now,
                    record["at_ns"].as_u64().ok_or("position")?,
                    1_048_576,
                    envelope_policy.as_ref(),
                )?;
                assert_eq!(
                    products.len(),
                    points.len() * if envelope_policy.is_some() { 2 } else { 1 }
                );
                for ((_, product), reference) in products
                    .iter()
                    .filter(|(_, p)| p.payload_schema_version == site_motion::SCHEMA)
                    .zip(points)
                {
                    let p: NominalSiteMotion = serde_json::from_value(product.payload.clone())?;
                    let track = &p.tracks[0];
                    if envelope_policy.is_some() {
                        let child = products
                            .iter()
                            .find(|(_, e)| {
                                e.payload_schema_version == eew_products::motion_envelope::SCHEMA
                                    && e.payload["site_id"] == p.site_id
                            })
                            .ok_or("envelope child")?;
                        let result: eew_products::motion_envelope::NominalMotionEnvelope =
                            serde_json::from_value(child.1.payload.clone())?;
                        result.validate()?;
                        let PointResult::DirectMotion { cell } = &track.result else {
                            return Err("direct point".into());
                        };
                        assert_eq!(result.pairs.len(), 1);
                        assert_eq!(result.pairs[0].result.value_si, cell.value_si);
                        assert_eq!(
                            result.pairs[0].result.dominance,
                            if cell.value_si.is_some() {
                                eew_products::motion_envelope::Dominance::DirectOnly
                            } else {
                                eew_products::motion_envelope::Dominance::Neither
                            }
                        );
                        assert_eq!(
                            result.reference_expiry_unix_nanos,
                            product.expiry_utc.map(|t| t.unix_nanos())
                        );
                        assert_eq!(
                            result.reference_payload_sha256,
                            format!(
                                "{:x}",
                                Sha256::digest(serde_json::to_vec(&product.payload)?)
                            )
                        );
                    }

                    assert_eq!(
                        track.parent_payload_sha256,
                        format!(
                            "{:x}",
                            Sha256::digest(serde_json::to_vec(&envelope.payload)?)
                        )
                    );
                    let PointResult::DirectMotion { cell } = &track.result else {
                        return Err("expected original direct operator".into());
                    };
                    let expected: eew_products::direct_motion::NowcastCell =
                        serde_json::from_value(reference["expected"].clone())?;
                    for (index, (a, b)) in [
                        (cell.value_si, expected.value_si),
                        (
                            cell.nearest_eligible_input_km,
                            expected.nearest_eligible_input_km,
                        ),
                        (
                            cell.mmi.as_ref().map(|v| v.value),
                            expected.mmi.as_ref().map(|v| v.value),
                        ),
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        assert_eq!(a.is_some(), b.is_some());
                        if let Some((a, b)) = a.zip(b) {
                            let difference = (a - b).abs();
                            max_difference[index] = max_difference[index].max(difference);
                            assert!(difference <= 1e-10 * a.abs().max(1.0), "{a} != {b}");
                        }
                    }
                    assert_eq!(cell.contributing_inputs, expected.contributing_inputs);
                    assert_eq!(cell.winning_input, expected.winning_input);
                    assert_eq!(cell.oldest_data_age_nanos, expected.oldest_data_age_nanos);
                    assert_eq!(cell.clipped, expected.clipped);
                    assert_eq!(cell.extrapolated, expected.extrapolated);
                    assert!(cell.total_sigma_ln.is_none() && cell.mmi_total_sigma.is_none());
                    supported += usize::from(cell.value_si.is_some());
                    lookups += 1;
                }
                if policy_preview {
                    use crate::site::policy::{
                        EVALUATIONS_SCHEMA, EvaluationHistory, PolicyConfig, PolicyLevel,
                        PolicyPreview, PolicyProfile, PolicyRule, Runtime,
                    };
                    for (operation, product) in &products {
                        store.apply(*operation, product.clone())?;
                    }
                    let config = PolicyConfig {
                        profiles: vec![PolicyProfile {
                            policy_id: "authored.natural.engineering.threshold".to_owned(),
                            policy_class: eew_core::DecisionPolicyClass::Human,
                            measure: frame.measure,
                            rule: PolicyRule::ObservedFiniteWindow,
                            // Fixed engineering exercise in the original measure's SI
                            // units; no selection, calibration or warning claim.
                            levels: vec![PolicyLevel {
                                ordinal: 1,
                                issue_score: 0.001,
                                retain_score: 0.0008,
                            }],
                            maximum_lease_nanos: 1_000_000_000,
                        }],
                    };
                    let mut runtime = Runtime::new(
                        config.clone(),
                        "retained.natural.engineering",
                        eew_domain::EvidenceClass::HistoricalScientificReplay,
                    )?;
                    let policy_products = runtime.products(
                        &store,
                        &sites.iter().collect::<Vec<_>>(),
                        &producer(),
                        now,
                        record["at_ns"].as_u64().ok_or("position")?,
                        (16_777_216, 2),
                    )?;
                    let product = policy_products.first().ok_or("policy preview")?;
                    let preview: PolicyPreview = serde_json::from_value(product.payload.clone())?;
                    preview.recorded_owner()?;
                    let original = policy_products
                        .iter()
                        .find(|p| p.payload_schema_version == EVALUATIONS_SCHEMA)
                        .ok_or("original evaluation history")?;
                    let history = EvaluationHistory::from_envelope(original, &preview)?;
                    assert!(history.missing_evaluation_sha256.is_empty());
                    assert!(
                        preview
                            .history
                            .iter()
                            .all(|r| history.evaluation_for(r.basis.evaluation_sha256).is_some())
                    );
                    original_evaluation_histories += 1;
                    let context = runtime
                        .recorded_context()
                        .ok_or("recorded policy context")?;
                    assert_eq!(serde_json::to_value(&context.preview)?, product.payload);
                    let mut restored =
                        Runtime::restore(config, "retained.natural.engineering", &preview)?;
                    restored.restore_evaluations(&history, &preview)?;
                    for product in policy_products {
                        store.apply(Operation::Upsert, product)?;
                    }
                    assert!(
                        restored
                            .products(
                                &store,
                                &sites.iter().collect::<Vec<_>>(),
                                &producer(),
                                now,
                                record["at_ns"].as_u64().ok_or("position")?,
                                (16_777_216, 2)
                            )?
                            .is_empty(),
                        "restoration must not renew or reissue"
                    );
                    reconstructed_policies += 1;
                    assert_eq!(preview.rows.len(), points.len());
                    for row in preview.rows {
                        let original = products
                            .iter()
                            .find(|(_, e)| {
                                e.product_id.as_str() == row.evaluation.reference_product_id
                            })
                            .ok_or("original point")?;
                        let point: NominalSiteMotion =
                            serde_json::from_value(original.1.payload.clone())?;
                        let PointResult::DirectMotion { cell } = &point.tracks[0].result else {
                            return Err("direct point".into());
                        };
                        assert_eq!(row.evaluation.score.value, cell.value_si);
                        assert_eq!(
                            row.evaluation.parent_payload_sha256,
                            point.tracks[0].parent_payload_sha256
                        );
                        assert!(!row.evaluation.score.total_uncertainty_known);
                        assert!(row.evaluation.score.physically_unwarnable.is_none());
                        policy_rows += 1;
                    }
                }
                if signed_transport {
                    use eew_core::{Clock, SystemClock};
                    use eew_protocol::signed::{
                        DevelopmentSigner, ReceiveClock, SignedMessage, SignedReceiver,
                        TrustedBackendKey, VerifiedMessage,
                    };
                    use eew_protocol::{
                        BackendMode, Capabilities, ClockRunState, ClockState, Limits,
                        LogicalMessage, PROTOCOL_VERSION, Rate, SNAPSHOT_SCHEMA, Snapshot,
                    };
                    for (operation, product) in &products {
                        store.apply(*operation, product.clone())?;
                    }
                    let limits = Limits {
                        maximum_message_bytes: 16_777_216,
                        maximum_snapshot_products: 10_000,
                        maximum_delta_changes: 1_024,
                        maximum_waveform_viewport_samples: 262_144,
                        journal_capacity: 1_000,
                        maximum_monitored_sites: 32,
                    };
                    // A historical product draft, not a claimed live publication.
                    // Authentication freshness uses a separate real host clock.
                    let snapshot = Snapshot {
                        schema_version: SNAPSHOT_SCHEMA.to_owned(),
                        protocol_version: PROTOCOL_VERSION.to_owned(),
                        message_id: identity("message.natural.signed-draft")?,
                        generated_utc: now,
                        backend_publication: None,
                        service_instance_id: identity("service.test")?,
                        stream_epoch: identity("epoch.test")?,
                        mode: BackendMode::ArchiveReplay,
                        sequence: store.sequence(),
                        earliest_journal_sequence_available: store.journal().earliest_retained_sequence(),
                        clock: ClockState {
                            state: ClockRunState::Paused,
                            observed_at_utc: now,
                            data_time_utc: Some(now),
                            replay_position_ns: Some(record["at_ns"].as_u64().ok_or("position")?),
                            clock_uncertainty_ns: 0,
                            rate: Rate::ORIGINAL,
                        },
                        capabilities: Capabilities {
                            protocol_versions: vec![PROTOCOL_VERSION.to_owned()],
                            product_schema_versions: store.products().iter().map(|p| p.payload_schema_version.clone()).collect(),
                            commands: vec![],
                            modes: vec![BackendMode::ArchiveReplay],
                            limits,
                        },
                        products: store.products().into_iter().cloned().collect(),
                        qualification: Some("retained natural development products; draft serialization integrity only, no publication or latency evidence".to_owned()),
                    };
                    snapshot.validate_publication_draft(limits)?;
                    let document = ring::signature::Ed25519KeyPair::generate_pkcs8(
                        &ring::rand::SystemRandom::new(),
                    )
                    .map_err(|_| "ephemeral test key generation")?;
                    let key = DevelopmentSigner::from_pkcs8(document.as_ref())?;
                    let nonce = eew_protocol::Sha256Hex::parse(&"a".repeat(64))?;
                    let mut receiver = SignedReceiver::new(
                        vec![TrustedBackendKey::from_hex(&key.public_key_hex())?],
                        nonce,
                        16_777_216,
                    )?;
                    let host = SystemClock::new();
                    let issue = ProtocolTimestamp::from_utc(host.now()?.utc.utc());
                    let original = LogicalMessage::Snapshot(Box::new(snapshot));
                    let signed = key.session(nonce).sign(&original, issue, 16_777_216)?;
                    let carrier: SignedMessage =
                        serde_json::from_slice(&serde_json::to_vec(&signed)?)?;
                    let received = host.now()?;
                    let VerifiedMessage::New(decoded) = receiver.verify(
                        &carrier,
                        ReceiveClock {
                            utc: ProtocolTimestamp::from_utc(received.utc.utc()),
                            monotonic: received.monotonic,
                        },
                    )?
                    else {
                        return Err("unexpected natural snapshot duplicate".into());
                    };
                    assert_eq!(*decoded, original);
                    assert_eq!(serde_json::to_string(&decoded)?, carrier.message_utf8);
                    signed_snapshots += 1;
                }
                assert_eq!(store.get(&envelope.product_id), Some(&envelope));
                records += 1;
            }
        }
        assert_eq!(records, 52);
        assert_eq!(lookups, 1128);
        assert!(supported > 0);
        let result = serde_json::json!({"evidence_class":"historical_scientific_replay","boundary":"retained original finite-window inputs and modeled frame-ready replay UTC; nominal surface references, not captured latency, source inference or selection",
            "records":records,"points":lookups,"supported":supported,"unavailable":lookups-supported,
            "maximum_absolute_si_difference":max_difference[0],"maximum_absolute_distance_difference_km":max_difference[1],"maximum_absolute_mmi_difference":max_difference[2],
            "named_maximum_checked":envelope_policy.is_some(),"policy_rows_checked":policy_rows,"reconstructed_policy_checkpoints_checked":reconstructed_policies,"original_evaluation_histories_checked":original_evaluation_histories,"signed_draft_snapshots_checked":signed_snapshots,
            "original_payloads_unchanged":true,"source_sha256":source_sha,"reviewed_individual_reference_subsets":reviewed_reference_subsets,"review_maximum_absolute_si_difference":review_max_si_difference});
        if let Ok(path) = std::env::var("EEW_NOMINAL_SITE_RESULT") {
            std::fs::write(path, serde_json::to_vec_pretty(&result)?)?;
        }
        Ok(())
    }
}
