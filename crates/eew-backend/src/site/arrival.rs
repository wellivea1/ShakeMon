//! Bounded nominal-coordinate references to original source/arrival revisions.
mod publication;
pub use publication::{RegionalSiteArrivalsReceiver, regional_publication_channel};

use crate::{BackendError, source::HistoricalSourceConfig};
use eew_core::{Clock, ClockReading};
use eew_domain::{MonotonicTimestamp, UtcTimestamp};
use eew_products::{
    arrival::{ArrivalField, Phase},
    geometry::{GeoPoint, slant_distance_km},
    site_arrival::{
        self, ArrivalReferenceState, ArrivalUnavailable, ConditionalArrivals, NominalSiteArrivals,
        OriginalParent, SiteReferenceClock, SourceArrivalReference,
    },
    site_motion::LocationTreatment,
    source_v2::SourceRevisionV2,
};
use eew_protocol::{
    Lifecycle, LineageKind, MonitoredSite, OpaqueId, ProducerIdentity, ProductEnvelope,
    ProductKind, ProductStore, ProtocolTimestamp, Revision, Sha256Hex,
};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

#[derive(Clone, Copy)]
pub(crate) enum Mode<'a> {
    Replay {
        now: ProtocolTimestamp,
        position: u64,
        session_start: UtcTimestamp,
    },
    Live {
        clock: &'a dyn Clock,
        configuration_sha256: &'a str,
        available: bool,
    },
}
pub(crate) struct Context<'a> {
    pub config: &'a HistoricalSourceConfig,
    pub system_config: Option<&'a HistoricalSourceConfig>,
    pub mode: Mode<'a>,
}
struct Parent<'a> {
    envelope: &'a ProductEnvelope,
    source: Option<SourceRevisionV2>,
    arrivals: [Option<OriginalParent>; 2],
    binding: bool,
    config: &'a HistoricalSourceConfig,
}

pub(crate) fn due(store: &ProductStore, monotonic: eew_domain::MonotonicTimestamp) -> bool {
    store.products().iter().any(|p| p.payload_schema_version == site_arrival::SCHEMA
        && serde_json::from_value::<NominalSiteArrivals>(p.payload.clone()).ok().is_some_and(|v|
            matches!(v.clock, SiteReferenceClock::Live {expiry_monotonic: Some(t),..} if monotonic >= t)))
}

pub(crate) fn products(
    store: &ProductStore,
    sites: &[&MonitoredSite],
    producer: &ProducerIdentity,
    context: &Context<'_>,
    byte_budget: usize,
) -> Result<Vec<ProductEnvelope>, BackendError> {
    project(
        &store.products(),
        |id| store.get(id),
        sites,
        producer,
        context,
        byte_budget,
    )
}

/// Projects a complete journal-admitted regional source cut at explicit private sites.
pub fn regional_products(
    originals: &[ProductEnvelope],
    previous: &BTreeMap<OpaqueId, ProductEnvelope>,
    sites: &[&MonitoredSite],
    producer: &ProducerIdentity,
    source: &crate::source::live::Summary,
    clock: &dyn Clock,
    byte_budget: usize,
) -> Result<Vec<ProductEnvelope>, BackendError> {
    project(
        &originals.iter().collect::<Vec<_>>(),
        |id| previous.get(id),
        sites,
        producer,
        &Context {
            config: &source.config.source,
            system_config: None,
            mode: Mode::Live {
                clock,
                configuration_sha256: &source.configuration_sha256,
                available: true,
            },
        },
        byte_budget,
    )
}

/// Returns the original monotonic lease of a live regional site reference.
pub fn regional_expiry(
    product: &ProductEnvelope,
) -> Result<Option<MonotonicTimestamp>, BackendError> {
    if product.product_kind != ProductKind::SiteImpact
        || product.payload_schema_version != site_arrival::SCHEMA
    {
        return Err(error(
            "regional site arrival lease requires the site reference contract",
        ));
    }
    let clock: SiteReferenceClock =
        serde_json::from_value(product.payload["clock"].clone()).map_err(error)?;
    match clock {
        SiteReferenceClock::Live {
            expiry_monotonic, ..
        } => Ok(expiry_monotonic),
        SiteReferenceClock::Replay { .. } => {
            Err(error("regional site arrival requires live timing"))
        }
    }
}

/// Closes the last admitted site references with value-free terminal revisions.
pub fn regional_withdrawals(
    confirmed: &[ProductEnvelope],
    reading: ClockReading,
    reason: &str,
) -> Result<Vec<ProductEnvelope>, BackendError> {
    confirmed
        .iter()
        .map(|original| {
            let mut withdrawn = original.clone();
            let mut reference: NominalSiteArrivals =
                serde_json::from_value(original.payload.clone()).map_err(error)?;
            withdrawn.revision = original
                .revision
                .next()
                .ok_or_else(|| error("regional site revision exhausted"))?;
            withdrawn.lifecycle = Lifecycle::Expired;
            withdrawn.created_utc = ProtocolTimestamp::from_utc(reading.utc.utc());
            withdrawn.effective_utc = withdrawn.created_utc;
            withdrawn.expiry_utc = Some(withdrawn.created_utc);
            withdrawn.status_reason = Some(reason.to_owned());
            reference.revision = withdrawn.revision.get();
            reference.state = ArrivalReferenceState::NoCurrentSources;
            reference.sources.clear();
            reference.parent_count = 0;
            reference.clock = SiteReferenceClock::Live {
                evaluation_utc: reading.utc.utc(),
                evaluation_monotonic: reading.monotonic,
                published_utc: reading.utc.utc(),
                published_monotonic: reading.monotonic,
                expiry_monotonic: None,
                clock_basis: site_arrival::LIVE_CLOCK_BASIS.to_owned(),
                data_age_qualified: false,
            };
            reference.validate().map_err(error)?;
            withdrawn.payload = serde_json::to_value(reference).map_err(error)?;
            withdrawn.validate().map_err(error)?;
            Ok(withdrawn)
        })
        .collect()
}

fn project<'a>(
    originals: &[&ProductEnvelope],
    previous: impl Fn(&OpaqueId) -> Option<&'a ProductEnvelope>,
    sites: &[&MonitoredSite],
    producer: &ProducerIdentity,
    context: &Context<'_>,
    byte_budget: usize,
) -> Result<Vec<ProductEnvelope>, BackendError> {
    if sites.is_empty() {
        return Ok(Vec::new());
    }
    let evaluation = match context.mode {
        Mode::Live { clock, .. } => Some(clock.now()?),
        Mode::Replay { .. } => None,
    };
    let available = !matches!(
        context.mode,
        Mode::Live {
            available: false,
            ..
        }
    );
    let sources: Vec<_> = originals
        .iter()
        .copied()
        .filter(|p| {
            available
                && p.product_kind == ProductKind::SourceRevision
                && p.lifecycle.is_current()
                && matches!(
                    p.payload_schema_version.as_str(),
                    SourceRevisionV2::SCHEMA | SourceRevisionV2::LIVE_SCHEMA
                )
                && match context.mode {
                    Mode::Replay { now, .. } => {
                        p.payload_schema_version == SourceRevisionV2::SCHEMA
                            && p.expiry_utc.is_none_or(|t| t > now)
                    }
                    Mode::Live { .. } => {
                        p.payload_schema_version == SourceRevisionV2::LIVE_SCHEMA
                            && serde_json::from_value::<SourceRevisionV2>(p.payload.clone())
                                .ok()
                                .is_some_and(|s| {
                                    s.live_timing.is_some_and(|t| {
                                        evaluation
                                            .is_some_and(|now| now.monotonic < t.expiry_monotonic)
                                    })
                                })
                    }
                }
        })
        .collect();
    let count = sources.len();
    let mut parents = Vec::new();
    if count <= site_arrival::MAX_SOURCES {
        for envelope in sources {
            let source = serde_json::from_value::<SourceRevisionV2>(envelope.payload.clone())
                .ok()
                .filter(|s| {
                    s.validate().is_ok()
                        && s.product_id == envelope.product_id.as_str()
                        && u64::from(s.revision) == envelope.revision.get()
                });
            let hypothesis_id = format!(
                "{}.hypothesis",
                envelope
                    .product_id
                    .as_str()
                    .strip_suffix(".source")
                    .unwrap_or(envelope.product_id.as_str())
            );
            let basis = originals
                .iter()
                .find(|p| p.product_id.as_str() == hypothesis_id)
                .and_then(|p| p.payload["observation_basis"].as_str());
            let config = if basis == Some("unselected_system_phase_pick") {
                context.system_config.unwrap_or(context.config)
            } else {
                context.config
            };
            let binding = source.as_ref().is_some_and(|s| match context.mode {
                Mode::Replay { .. } => {
                    s.live_timing.is_none()
                        && matches!(
                            basis,
                            Some(
                                "unselected_system_phase_pick"
                                    | "external_uncertain_phase_reference"
                            )
                        )
                }
                Mode::Live {
                    configuration_sha256,
                    ..
                } => {
                    s.live_timing.as_ref().is_some_and(|t| {
                        evaluation.is_some_and(|now| t.published_monotonic <= now.monotonic)
                    }) && s.model_hashes.iter().any(|(name, hash)| {
                        name == "development-consumed-config/1" && hash == configuration_sha256
                    })
                }
            });
            let mut arrivals = [None, None];
            for (i, phase) in [Phase::P, Phase::S].into_iter().enumerate() {
                for original in originals {
                    if original.product_kind != ProductKind::ArrivalField
                        || !original.lifecycle.is_current()
                        || original.payload_schema_version != ArrivalField::SCHEMA
                    {
                        continue;
                    }
                    let Ok(field) =
                        serde_json::from_value::<ArrivalField>(original.payload.clone())
                    else {
                        continue;
                    };
                    if field.validate().is_err()
                        || field.phase != phase
                        || field.source_revision_id
                            != format!("{}:{}", envelope.product_id, envelope.revision.get())
                        || field.grid != config.fitting.grid
                        || field.velocity_model_id != config.fitting.model.model_id
                    {
                        continue;
                    }
                    let current = match context.mode {
                        Mode::Replay { now, .. } => original.expiry_utc.is_none_or(|t| t > now),
                        Mode::Live { .. } => {
                            serde_json::from_value::<eew_products::source_v2::LiveSourceTiming>(
                                original.payload["live_timing"].clone(),
                            )
                            .ok()
                            .is_some_and(|t| {
                                t.validate().is_ok()
                                    && evaluation.is_some_and(|now| {
                                        t.published_monotonic <= now.monotonic
                                            && now.monotonic < t.expiry_monotonic
                                    })
                            })
                        }
                    };
                    if current {
                        if arrivals[i].is_some() {
                            return Err(error("ambiguous original arrival"));
                        }
                        arrivals[i] = Some(parent(original)?);
                    }
                }
            }
            parents.push(Parent {
                envelope,
                source,
                arrivals,
                binding,
                config,
            });
        }
    }
    let mut output = Vec::new();
    for site in sites {
        let id = crate::identity(&format!("site-arrivals/{}", site.site_id))?;
        let previous = previous(&id);
        let revision = previous.map_or(Ok(Revision::FIRST), |p| {
            p.revision
                .next()
                .ok_or_else(|| error("site arrival revision exhausted"))
        })?;
        let mut reference = NominalSiteArrivals {
            schema_version: site_arrival::SCHEMA.to_owned(),
            product_id: id.as_str().to_owned(),
            revision: revision.get(),
            site_id: site.site_id.as_str().to_owned(),
            site_revision: site.revision.get(),
            horizontal_coordinate_uncertainty_metres: site.horizontal_uncertainty_metres,
            location_treatment: LocationTreatment::ConditionalNominalSurfaceOnly,
            clock: match context.mode {
                Mode::Replay { now, position, .. } => SiteReferenceClock::Replay {
                    evaluated_replay_nanos: position,
                    evaluated_unix_nanos: now.unix_nanos(),
                },
                Mode::Live { .. } => {
                    let now = evaluation.ok_or_else(|| error("live evaluation clock"))?;
                    SiteReferenceClock::Live {
                        evaluation_utc: now.utc.utc(),
                        evaluation_monotonic: now.monotonic,
                        published_utc: now.utc.utc(),
                        published_monotonic: now.monotonic,
                        expiry_monotonic: None,
                        clock_basis: site_arrival::LIVE_CLOCK_BASIS.to_owned(),
                        data_age_qualified: false,
                    }
                }
            },
            state: if !site.active {
                ArrivalReferenceState::SiteInactive
            } else if count == 0 {
                ArrivalReferenceState::NoCurrentSources
            } else if count > site_arrival::MAX_SOURCES {
                ArrivalReferenceState::InputCapacityExceeded
            } else {
                ArrivalReferenceState::SourcesEvaluated
            },
            parent_count: count,
            sources: Vec::new(),
            experimental: true,
            warning_capability: false,
            qualification: site_arrival::QUALIFICATION.to_owned(),
        };
        if reference.state == ArrivalReferenceState::SourcesEvaluated {
            let point =
                GeoPoint::new(site.latitude_degrees, site.longitude_degrees, 0.0).map_err(error)?;
            for input in &parents {
                reference.sources.push(track(input, &point, context)?);
            }
        }
        if let Mode::Live { clock, .. } = context.mode {
            let completed = clock.now()?;
            let start = evaluation.ok_or_else(|| error("live evaluation clock"))?;
            if completed.monotonic < start.monotonic {
                return Err(error("site reference clock regressed"));
            }
            // A lease that elapsed during this computation cannot publish a value.
            reference.sources.retain(|s| {
                s.source_expiry_monotonic
                    .is_some_and(|t| completed.monotonic < t)
            });
            for source in &mut reference.sources {
                if source
                    .original_arrivals
                    .iter()
                    .flatten()
                    .any(|p| p.expiry_monotonic.is_some_and(|t| completed.monotonic >= t))
                {
                    source.values = None;
                    source.unavailable = Some(ArrivalUnavailable::ClockOrLeaseUnavailable);
                }
            }
            if reference.state == ArrivalReferenceState::SourcesEvaluated {
                reference.parent_count = reference.sources.len();
                if reference.sources.is_empty() {
                    reference.state = ArrivalReferenceState::NoCurrentSources;
                }
            }
            if let SiteReferenceClock::Live {
                published_utc,
                published_monotonic,
                expiry_monotonic,
                ..
            } = &mut reference.clock
            {
                *published_utc = completed.utc.utc();
                *published_monotonic = completed.monotonic;
                *expiry_monotonic = reference
                    .sources
                    .iter()
                    .flat_map(|s| {
                        std::iter::once(&s.source).chain(s.original_arrivals.iter().flatten())
                    })
                    .filter_map(|p| p.expiry_monotonic)
                    .filter(|t| completed.monotonic < *t)
                    .min();
            }
        }
        let budget = byte_budget / sites.len();
        let mut envelope = publish(site, producer, revision, &reference)?;
        if serde_json::to_vec(&envelope).map_err(error)?.len() > budget {
            reference.state = ArrivalReferenceState::MessageBudgetExceeded;
            reference.sources.clear();
            if let SiteReferenceClock::Live {
                expiry_monotonic, ..
            } = &mut reference.clock
            {
                *expiry_monotonic = None;
            }
            envelope = publish(site, producer, revision, &reference)?;
            if serde_json::to_vec(&envelope).map_err(error)?.len() > budget {
                continue;
            }
        }
        if let Some(previous) = previous {
            let mut repeated = reference;
            repeated.revision = previous.revision.get();
            if let Ok(old) = serde_json::from_value::<NominalSiteArrivals>(previous.payload.clone())
            {
                // Clock advancement alone does not create scientific/reference revisions.
                repeated.clock = old.clock;
                if serde_json::to_value(&repeated).map_err(error)? == previous.payload {
                    continue;
                }
            }
        }
        output.push(envelope);
    }
    Ok(output)
}

fn track(
    parent: &Parent<'_>,
    receiver: &GeoPoint,
    context: &Context<'_>,
) -> Result<SourceArrivalReference, BackendError> {
    let mut result = SourceArrivalReference {
        source: self::parent(parent.envelope)?,
        original_arrivals: parent.arrivals.clone(),
        source_expiry_monotonic: parent
            .source
            .as_ref()
            .and_then(|s| s.live_timing.as_ref())
            .map(|t| t.expiry_monotonic),
        values: None,
        unavailable: Some(ArrivalUnavailable::InputValidationRefused),
    };
    let Some(source) = parent.source.as_ref().filter(|_| parent.binding) else {
        return Ok(result);
    };
    let Some(point) = source.geometry.hypocenter() else {
        result.unavailable = Some(ArrivalUnavailable::TentativeSource);
        return Ok(result);
    };
    if context
        .config
        .fitting
        .grid
        .cell_containing(receiver.latitude_deg(), receiver.longitude_deg())
        .is_none()
    {
        result.unavailable = Some(ArrivalUnavailable::OutsideDeclaredGrid);
        return Ok(result);
    }
    let distance = slant_distance_km(point, receiver);
    if distance > parent.config.fitting.maximum_distance_km {
        result.unavailable = Some(ArrivalUnavailable::OutsideDeclaredDistance);
        return Ok(result);
    }
    if parent.arrivals.iter().any(Option::is_none) {
        result.unavailable = Some(ArrivalUnavailable::OriginalArrivalsAbsent);
        return Ok(result);
    }
    let start = match context.mode {
        Mode::Replay { session_start, .. } => session_start,
        Mode::Live { .. } => {
            source
                .live_timing
                .as_ref()
                .ok_or_else(|| error("source original clock"))?
                .session_start_utc
        }
    };
    result.values = Some(ConditionalArrivals {
        source_session_start_unix_nanos: start.unix_nanos(),
        model_id: parent.config.fitting.model.model_id.clone(),
        source_configuration_sha256: source
            .model_hashes
            .iter()
            .find(|(name, _)| name == "development-consumed-config/1")
            .ok_or_else(|| error("source original configuration"))?
            .1
            .clone(),
        slant_distance_km: distance,
        p_sensitivity_s: parent.config.fitting.model.point_arrivals_s(
            Phase::P,
            source.origin_time.nominal_s,
            point,
            receiver,
        ),
        s_sensitivity_s: parent.config.fitting.model.point_arrivals_s(
            Phase::S,
            source.origin_time.nominal_s,
            point,
            receiver,
        ),
    });
    result.unavailable = None;
    Ok(result)
}
fn parent(p: &ProductEnvelope) -> Result<OriginalParent, BackendError> {
    Ok(OriginalParent {
        product_id: p.product_id.as_str().to_owned(),
        revision: p.revision.get(),
        schema: p.payload_schema_version.clone(),
        envelope_sha256: format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(p).map_err(error)?)
        ),
        expiry_monotonic: serde_json::from_value::<eew_products::source_v2::LiveSourceTiming>(
            p.payload["live_timing"].clone(),
        )
        .ok()
        .map(|t| t.expiry_monotonic),
    })
}
fn publish(
    site: &MonitoredSite,
    producer: &ProducerIdentity,
    revision: Revision,
    reference: &NominalSiteArrivals,
) -> Result<ProductEnvelope, BackendError> {
    reference.validate().map_err(error)?;
    let now = match reference.clock {
        SiteReferenceClock::Replay {
            evaluated_unix_nanos,
            ..
        } => ProtocolTimestamp::from_utc(
            UtcTimestamp::from_unix_nanos(evaluated_unix_nanos).map_err(error)?,
        ),
        SiteReferenceClock::Live { published_utc, .. } => {
            ProtocolTimestamp::from_utc(published_utc)
        }
    };
    let mut lineage = vec![crate::scenario::lineage(
        LineageKind::Configuration,
        &format!(
            "{}:{}",
            super::site_state_product_id(&site.site_id)?,
            site.revision.get()
        ),
    )?];
    for source in &reference.sources {
        for original in
            std::iter::once(&source.source).chain(source.original_arrivals.iter().flatten())
        {
            let mut link = crate::scenario::lineage(LineageKind::Product, &original.product_id)?;
            link.sha256 = Some(Sha256Hex::parse(&original.envelope_sha256).map_err(error)?);
            lineage.push(link);
        }
    }
    let mut envelope = crate::scenario::envelope(
        producer,
        now,
        &reference.product_id,
        ProductKind::SiteImpact,
        site_arrival::SCHEMA,
        revision,
        Lifecycle::Active,
        lineage,
        serde_json::to_value(reference).map_err(error)?,
    )?;
    if let SiteReferenceClock::Live {
        published_monotonic,
        expiry_monotonic: Some(expiry),
        ..
    } = reference.clock
    {
        let remaining = i64::try_from(
            expiry
                .nanos()
                .checked_sub(published_monotonic.nanos())
                .ok_or_else(|| error("site arrival lease"))?,
        )
        .map_err(error)?;
        envelope.expiry_utc = Some(ProtocolTimestamp::from_utc(
            UtcTimestamp::from_unix_nanos(
                now.unix_nanos()
                    .checked_add(remaining)
                    .ok_or_else(|| error("site arrival UTC lease overflow"))?,
            )
            .map_err(error)?,
        ));
    }
    Ok(envelope)
}
fn error(e: impl std::fmt::Display) -> BackendError {
    crate::site::SiteRegistryError::Projection {
        reason: e.to_string(),
    }
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{origin, producer};
    use eew_domain::{MonotonicTimestamp, ServerReceiptTimestamp};
    use eew_products::{
        arrival::VelocityModel,
        grid::Grid,
        source::{LifecycleState, MagnitudeEstimate, SourceGeometry},
        source_v2::{LiveSourceTiming, OriginTimeEstimate},
    };
    use eew_protocol::{Operation, RevisionJournal};

    fn instant(nanos: i64) -> ProtocolTimestamp {
        ProtocolTimestamp::from_utc(
            UtcTimestamp::from_unix_nanos(origin().unix_nanos() + nanos).unwrap(),
        )
    }
    fn config() -> HistoricalSourceConfig {
        HistoricalSourceConfig {
            ground_motion: None,
            intensity: None,
            fitting: eew_source::SourceConfig {
                model: VelocityModel::new("authored.site", 6.0, 3.5, 0.1).unwrap(),
                grid: Grid::new("authored.site", 33.0, 35.0, -119.0, -117.0, 2, 2).unwrap(),
                fixed_depth_km: 10.0,
                additional_depths_km: Vec::new(),
                residual_tolerance_s: 0.3,
                minimum_stations: 4,
                maximum_hypotheses: 4,
                maximum_observations: 64,
                maximum_distance_km: 200.0,
                refinement_rounds: 1,
                maximum_evaluations: 2_000_000,
                search_strategy: eew_source::SearchStrategy::CoarseConsensusV1,
            },
            availability_delay_nanos: 0,
            observation_window_nanos: 30_000_000_000,
            event_lease_nanos: 15_000_000_000,
            maximum_updates: 64,
            maximum_total_evaluations: 20_000_000,
        }
    }
    fn fixture(live: bool) -> ProductStore {
        let config = config();
        let geometry = GeoPoint::new(34.0, -118.0, 10.0).unwrap();
        let source = SourceRevisionV2 {
            schema_version: if live {
                SourceRevisionV2::LIVE_SCHEMA
            } else {
                SourceRevisionV2::SCHEMA
            }
            .to_owned(),
            product_id: "authored.source".to_owned(),
            revision: 1,
            geometry: SourceGeometry::PointSource {
                hypocenter: geometry,
            },
            effective_time_s: 10.0,
            generated_time_s: 10.0,
            origin_time: OriginTimeEstimate {
                nominal_s: 1.25,
                earliest_s: None,
                latest_s: None,
            },
            horizontal_uncertainty_km: None,
            depth_uncertainty_km: None,
            magnitude: MagnitudeEstimate::Unavailable,
            lifecycle: LifecycleState::Stable,
            evidence_class: "component_only".to_owned(),
            supersedes_revision: None,
            expiry_time_s: Some(20.0),
            model_hashes: vec![("development-consumed-config/1".to_owned(), "0".repeat(64))],
            input_observation_ids: vec!["authored.pick".to_owned()],
            qualification: "authored engineering source; no accuracy claim".to_owned(),
            live_timing: live.then(|| LiveSourceTiming {
                fitting_performed: true,
                session_start_utc: origin().utc(),
                fitting_started_utc: instant(8_000_000_000).utc(),
                fitting_started_monotonic: MonotonicTimestamp::from_nanos(8_000_000_000),
                fitting_completed_utc: instant(9_000_000_000).utc(),
                fitting_completed_monotonic: MonotonicTimestamp::from_nanos(9_000_000_000),
                published_utc: instant(10_000_000_000).utc(),
                published_monotonic: MonotonicTimestamp::from_nanos(10_000_000_000),
                expiry_monotonic: MonotonicTimestamp::from_nanos(20_000_000_000),
                clock_basis: eew_products::source_v2::LIVE_CLOCK_BASIS.to_owned(),
                data_age_qualified: false,
            }),
        };
        source.validate().unwrap();
        let mut store = ProductStore::new(
            RevisionJournal::new(
                crate::identity("service.site.test").unwrap(),
                crate::identity("epoch.site.test").unwrap(),
                128,
            )
            .unwrap(),
        );
        let mut source_envelope = crate::scenario::envelope(
            &producer(),
            instant(10_000_000_000),
            "authored.source",
            ProductKind::SourceRevision,
            &source.schema_version,
            Revision::FIRST,
            Lifecycle::Active,
            vec![],
            serde_json::to_value(&source).unwrap(),
        )
        .unwrap();
        source_envelope.expiry_utc = Some(instant(20_000_000_000));
        store.apply(Operation::Upsert, source_envelope).unwrap();
        let hypothesis = crate::scenario::envelope(
            &producer(),
            instant(10_000_000_000),
            "authored.hypothesis",
            ProductKind::EventHypothesis,
            "eew.product.event-hypothesis/1",
            Revision::FIRST,
            Lifecycle::Active,
            vec![],
            serde_json::json!({"observation_basis":"unselected_system_phase_pick"}),
        )
        .unwrap();
        store.apply(Operation::Upsert, hypothesis).unwrap();
        for phase in [Phase::P, Phase::S] {
            let id = format!("authored.arrival.{}", phase.label());
            let field = eew_products::arrival::point_source_arrival_field(
                eew_products::arrival::ArrivalFieldRequest {
                    product_id: id.clone(),
                    source_revision_id: "authored.source:1".to_owned(),
                    phase,
                    origin_time_s: 1.25,
                    model: &config.fitting.model,
                    grid: &config.fitting.grid,
                    evidence_class: source.evidence_class.clone(),
                },
                &geometry,
            )
            .unwrap();
            let mut payload = serde_json::to_value(field).unwrap();
            if let Some(timing) = &source.live_timing {
                payload["live_timing"] = serde_json::to_value(timing).unwrap();
            }
            let mut envelope = crate::scenario::envelope(
                &producer(),
                instant(10_000_000_000),
                &id,
                ProductKind::ArrivalField,
                ArrivalField::SCHEMA,
                Revision::FIRST,
                Lifecycle::Active,
                vec![],
                payload,
            )
            .unwrap();
            envelope.expiry_utc = Some(instant(20_000_000_000));
            store.apply(Operation::Upsert, envelope).unwrap();
        }
        store
    }
    fn clock(nanos: u64, utc: i64) -> eew_core::ManualClock {
        eew_core::ManualClock::new(
            ServerReceiptTimestamp::new(instant(utc).utc()),
            MonotonicTimestamp::from_nanos(nanos),
        )
    }

    #[test]
    fn host_source_policy_joins_exact_live_parents_and_caps_positive_score_at_lead_boundary()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::site::policy::{ConditionUnavailable, HostSourcePolicy};
        use crate::source::{
            IndeterminatePhasePolicy, SystemSourceConfig, live::Publisher,
            prediction::RegionalPredictionRequest,
        };
        use eew_products::source_prediction::{MODEL_ID, Measure};

        let config = config();
        let regional = Publisher::new_regional(
            &producer(),
            &serde_json::to_vec(&SystemSourceConfig {
                source: config.clone(),
                indeterminate_phase: IndeterminatePhasePolicy::Exclude,
            })?,
            "authored.policy",
            origin().utc(),
        )?;
        let mut originals: Vec<_> = fixture(true).products().into_iter().cloned().collect();
        for input in &mut originals {
            input.producer.configuration_sha256 =
                Sha256Hex::parse(&regional.summary.configuration_sha256)?;
            if input.product_kind == ProductKind::SourceRevision {
                input.payload["model_hashes"][0][1] =
                    serde_json::json!(regional.summary.configuration_sha256);
                input.payload["magnitude"] = serde_json::to_value(
                    eew_products::source::MagnitudeEstimate::ProvisionalUncalibrated {
                        value: 6.0,
                        scale: "Mw".to_owned(),
                        uncertainty: None,
                    },
                )?;
            }
        }
        let source = originals
            .iter()
            .find(|p| p.product_kind == ProductKind::SourceRevision)
            .ok_or("authored source")?;
        let mut site = super::super::motion::tests::site();
        site.latitude_degrees = 34.45;
        site.longitude_degrees = -118.0;
        site.persistence = eew_protocol::SitePersistencePolicy::LocalFile;
        let point = GeoPoint::new(site.latitude_degrees, site.longitude_degrees, 0.0)?;
        let now = clock(10_000_000_000, 10_000_000_000);
        let arrivals = regional_products(
            &originals,
            &BTreeMap::new(),
            &[&site],
            &producer(),
            &regional.summary,
            &now,
            65_536,
        )?
        .pop()
        .ok_or("authored arrival output")?;
        let forecast = RegionalPredictionRequest::from_bytes(&serde_json::to_vec(&serde_json::json!({
            "model_id": MODEL_ID, "grid": config.fitting.grid,
            "region": "western_north_america_active_shallow_crust", "fault_style": "unspecified",
            "distance_basis": "point_surface_projection_scenario",
            "reference_site": {"vs30_mps":760.0,"label":"authored uniform rock"},
            "selected_sa_periods_s": [],
        }))?)?.bind(&regional.summary).products(source, &now)?.into_iter()
            .find(|p| p.payload["measure"] == serde_json::to_value(Measure::Pga).unwrap())
            .ok_or("authored forecast")?;
        let field: eew_products::source_prediction::SourcePredictionField =
            serde_json::from_value(forecast.payload.clone())?;
        let threshold = eew_source::ground_motion::predict_point(
            &field.config,
            &field.source,
            &point,
            Measure::Pga,
        )?
        .prediction
        .ok_or("authored Mw should predict")?
        .median_si;
        let bytes = serde_json::to_vec(&serde_json::json!({
            "site": site, "evidence_class": "component_only",
            "policy":{"profiles":[{
                "policy_id":"authored-conditional", "policy_class":"human", "measure":"pga",
                "rule":{"kind":"conditional_source", "exceedance_threshold_si":threshold,
                    "minimum_nominal_lead_s":2.0, "velocity_model":config.fitting.model},
                "levels":[{"ordinal":1,"issue_score":0.4,"retain_score":0.2}],
                "maximum_lease_nanos":60_000_000_000_u64,
            }]}
        }))?;
        let policy = HostSourcePolicy::new(&bytes, now.now()?)?;
        let accepted = policy.assess(&forecast, &arrivals, now.now()?)?;
        assert!(
            (accepted
                .score
                .value
                .ok_or("positive conditional probability")?
                - 0.5)
                .abs()
                < 1e-13
        );
        let nominal = 1.25
            + slant_distance_km(
                field.source.geometry.hypocenter().ok_or("hypocenter")?,
                &point,
            ) / 3.5
            - 10.0;
        assert!((accepted.score.nominal_s_lead_s.ok_or("nominal lead")? - nominal).abs() < 1e-12);
        let lease = accepted
            .valid_until_monotonic
            .ok_or("lead deadline")?
            .nanos()
            - 10_000_000_000;
        assert_eq!(
            accepted.valid_until_utc_nanos,
            Some(instant(10_000_000_000 + i64::try_from(lease)?).unix_nanos())
        );
        assert!(lease < 10_000_000_000);
        assert!(
            (std::time::Duration::from_nanos(lease).as_secs_f64() - (nominal - 2.0)).abs() < 2e-9
        );
        assert!(!accepted.warning_capability);
        let late = clock(19_000_000_000, 19_000_000_000);
        let refused = policy.assess(&forecast, &arrivals, late.now()?)?;
        assert_eq!(
            refused.score.unavailable,
            Some(ConditionUnavailable::NominalLeadRequirementNotMet)
        );
        assert!(
            refused
                .score
                .nominal_s_lead_s
                .is_some_and(|lead| lead < 0.0)
        );
        let mut unmatched = arrivals.clone();
        unmatched.payload["sources"][0]["source"]["envelope_sha256"] =
            serde_json::json!("a".repeat(64));
        let refused = policy.assess(&forecast, &unmatched, now.now()?)?;
        assert_eq!(
            refused.score.unavailable,
            Some(ConditionUnavailable::ReferenceUnavailable)
        );
        assert!(refused.source_envelope_sha256.is_none());
        let mut wrong_model: serde_json::Value = serde_json::from_slice(&bytes)?;
        wrong_model["policy"]["profiles"][0]["rule"]["velocity_model"]["s_velocity_km_s"] =
            serde_json::json!(3.6);
        let policy = HostSourcePolicy::new(&serde_json::to_vec(&wrong_model)?, now.now()?)?;
        let refused = policy.assess(&forecast, &arrivals, now.now()?)?;
        assert_eq!(
            refused.score.unavailable,
            Some(ConditionUnavailable::IncompatibleTrack)
        );
        Ok(())
    }

    #[test]
    fn nominal_site_arrivals_match_hand_vertical_path_and_original_grid_without_interpolation() {
        for live in [false, true] {
            let mut store = fixture(live);
            let config = config();
            let clock = clock(10_000_000_000, 10_000_000_000);
            let mut site = super::super::motion::tests::site();
            site.latitude_degrees = 34.0;
            site.longitude_degrees = -118.0;
            let hash = "0".repeat(64);
            let context = Context {
                config: &config,
                system_config: None,
                mode: if live {
                    Mode::Live {
                        clock: &clock,
                        configuration_sha256: &hash,
                        available: true,
                    }
                } else {
                    Mode::Replay {
                        now: instant(10_000_000_000),
                        position: 10_000_000_000,
                        session_start: origin().utc(),
                    }
                },
            };
            let original = store.products().into_iter().cloned().collect::<Vec<_>>();
            let result = products(&store, &[&site], &producer(), &context, 65_536).unwrap();
            assert_eq!(result.len(), 1);
            let value: NominalSiteArrivals =
                serde_json::from_value(result[0].payload.clone()).unwrap();
            value.validate().unwrap();
            let point = value.sources[0].values.as_ref().unwrap();
            assert_eq!(point.slant_distance_km, 10.0);
            assert_eq!(
                point.p_sensitivity_s,
                [
                    1.25 + 10.0 / (6.0 * 1.1),
                    1.25 + 10.0 / 6.0,
                    1.25 + 10.0 / (6.0 * 0.9)
                ]
            );
            assert_eq!(
                point.s_sensitivity_s,
                [
                    1.25 + 10.0 / (3.5 * 1.1),
                    1.25 + 10.0 / 3.5,
                    1.25 + 10.0 / (3.5 * 0.9)
                ]
            );
            assert_eq!(
                original,
                store.products().into_iter().cloned().collect::<Vec<_>>()
            );
            store.apply(Operation::Upsert, result[0].clone()).unwrap();
            assert!(
                products(&store, &[&site], &producer(), &context, 65_536)
                    .unwrap()
                    .is_empty()
            );
            let native = config.fitting.grid.cell_center(0, 0).unwrap();
            site.latitude_degrees = native.latitude_deg();
            site.longitude_degrees = native.longitude_deg();
            site.revision = site.revision.next().unwrap();
            let result = products(&store, &[&site], &producer(), &context, 65_536).unwrap();
            let value: NominalSiteArrivals =
                serde_json::from_value(result[0].payload.clone()).unwrap();
            for (i, phase) in [Phase::P, Phase::S].into_iter().enumerate() {
                let id = crate::identity(&format!("authored.arrival.{}", phase.label())).unwrap();
                let field: ArrivalField =
                    serde_json::from_value(store.get(&id).unwrap().payload.clone()).unwrap();
                let triple = if i == 0 {
                    value.sources[0].values.as_ref().unwrap().p_sensitivity_s
                } else {
                    value.sources[0].values.as_ref().unwrap().s_sensitivity_s
                };
                assert_eq!(
                    triple,
                    [field.earliest_s[0], field.nominal_s[0], field.latest_s[0]]
                );
            }
        }
    }
    #[test]
    fn nominal_site_arrival_monotonic_expiry_disconnect_and_budget_do_not_mutate_originals() {
        let mut store = fixture(true);
        let config = config();
        let hash = "0".repeat(64);
        let mut site = super::super::motion::tests::site();
        site.latitude_degrees = 34.0;
        site.longitude_degrees = -118.0;
        let start = clock(10_000_000_000, 10_000_000_000);
        let context = Context {
            config: &config,
            system_config: None,
            mode: Mode::Live {
                clock: &start,
                configuration_sha256: &hash,
                available: true,
            },
        };
        let first = products(&store, &[&site], &producer(), &context, 65_536).unwrap();
        store.apply(Operation::Upsert, first[0].clone()).unwrap();
        let late = clock(20_000_000_000, 1_000_000_000);
        assert!(due(&store, MonotonicTimestamp::from_nanos(20_000_000_000)));
        let context = Context {
            config: &config,
            system_config: None,
            mode: Mode::Live {
                clock: &late,
                configuration_sha256: &hash,
                available: true,
            },
        };
        let expired = products(&store, &[&site], &producer(), &context, 65_536).unwrap();
        let value: NominalSiteArrivals =
            serde_json::from_value(expired[0].payload.clone()).unwrap();
        assert_eq!(value.state, ArrivalReferenceState::NoCurrentSources);
        assert!(value.sources.is_empty());
        let offline = Context {
            config: &config,
            system_config: None,
            mode: Mode::Live {
                clock: &start,
                configuration_sha256: &hash,
                available: false,
            },
        };
        let off = products(&store, &[&site], &producer(), &offline, 65_536).unwrap();
        assert!(
            serde_json::from_value::<NominalSiteArrivals>(off[0].payload.clone())
                .unwrap()
                .sources
                .is_empty()
        );
        assert!(
            products(&store, &[&site], &producer(), &context, 0)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            store
                .get(&crate::identity("authored.source").unwrap())
                .unwrap()
                .revision,
            Revision::FIRST
        );
    }
}
