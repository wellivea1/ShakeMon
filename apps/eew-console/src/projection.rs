//! Backend envelopes, projected into the products the scene builder draws.
//!
//! This is the join between the two halves of the cutover. The backend owns
//! what is true and publishes it as envelopes; `eew-viz` draws typed products;
//! this turns one into the other and does nothing else. In particular it does
//! not compute a source, an arrival, a ground motion, an intensity, or a
//! lifecycle — if a value is not in an envelope, it is not on the screen.
//!
//! A payload that will not decode is dropped rather than guessed at. The
//! console then draws a map with something missing, which is honest, instead of
//! a map with something invented, which is not.

use eew_backend::lifecycle::{LIFECYCLE_VIEW_SCHEMA, LifecycleView};
use eew_backend::{
    WaveformViewport,
    live_station::{count_window, motion::ResponseEligibility, vertical_motion},
};

mod decision;
#[cfg(test)]
mod regional_nowcast_tests;
mod site_policy;
pub use decision::{DecisionProjection, RegionalDecisionEnd};
#[cfg(test)]
pub(crate) use decision::{
    amended_regional_envelopes_for_tests, envelopes_for_tests as decision_envelopes_for_tests,
    expired_envelopes_for_tests as expired_decision_envelopes_for_tests,
    source_linked_terminal_envelopes_for_tests,
};
use eew_products::{
    arrival::ArrivalField,
    detection::DetectionCandidate,
    geometry::GeoPoint,
    grid::Grid,
    ground_motion::{GroundMotionGrid, ProductKind, StationObservation},
    ground_motion_v2::{STATION_MOTION_SCHEMA, StationMotionObservation},
    phase_pick::PhasePick,
    rupture::FaultPatch,
    site::{SITE_IMPACT_UNAVAILABLE_SCHEMA, SiteImpactUnavailable},
    source::{SourceGeometry, SourceRevision},
    station_intensity::{STATION_MMI_SCHEMA, StationMmiObservation},
};
use eew_protocol::{
    Lifecycle, LineageKind, LineageReference, MONITORED_SITE_STATE_SCHEMA, MonitoredSite, OpaqueId,
    ProductEnvelope, ProductKind as EnvelopeKind, ProtocolTimestamp, Revision, Sha256Hex,
};

/// One product the backend holds, as this console can describe it.
///
/// Every kind is recorded here, including the ones no view draws yet. Campaign
/// section 9.1 asks that the client accept the full product set without another
/// architecture; this is what makes that true, because a kind arriving for the
/// first time is described rather than dropped, and gains a typed view when one
/// exists rather than gaining a place to exist.
///
/// It carries no payload. A console that stored the scientific content of a
/// product it cannot interpret would be one refactor away from drawing it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HeldProduct {
    pub product_id: OpaqueId,
    pub kind: EnvelopeKind,
    /// The payload's own contract version, which this console does not parse.
    pub payload_schema_version: String,
    pub revision: Revision,
    pub lifecycle: Lifecycle,
    /// The component that produced it. Two components publishing the same kind
    /// is disagreement, and it is visible here rather than resolved silently.
    pub producer: String,
    pub effective_utc: ProtocolTimestamp,
    pub expiry_utc: Option<ProtocolTimestamp>,
    /// Why it was cancelled or expired, when it was.
    pub status_reason: Option<String>,
    /// Whether a typed view in this console drew it.
    ///
    /// False covers two different situations that look identical on a map:
    /// a kind this console has no view for, and a payload that would not
    /// decode. Both mean the product exists and is not on the screen, which is
    /// what a reader needs to know.
    pub drawn: bool,
    /// The console recognized the kind but refused its payload or schema.
    pub decode_failed: bool,
    /// Local display withholding; never changes the backend's lifecycle/body.
    pub display_withheld_reason: Option<String>,
    /// Display ID of a decoded field, which can differ from its envelope ID.
    field_id: Option<String>,
}

impl HeldProduct {
    fn of(envelope: &ProductEnvelope, drawn: bool, decode_failed: bool) -> Self {
        Self {
            product_id: envelope.product_id.clone(),
            kind: envelope.product_kind,
            payload_schema_version: envelope.payload_schema_version.clone(),
            revision: envelope.revision,
            lifecycle: envelope.lifecycle,
            producer: envelope.producer.component.clone(),
            effective_utc: envelope.effective_utc,
            expiry_utc: envelope.expiry_utc,
            status_reason: envelope.status_reason.clone(),
            drawn,
            decode_failed,
            display_withheld_reason: None,
            field_id: match envelope.product_kind {
                EnvelopeKind::ArrivalField | EnvelopeKind::GroundMotionGrid if drawn => {
                    envelope.payload["product_id"].as_str().map(str::to_owned)
                }
                _ => None,
            },
        }
    }
}

/// One validated station product with its envelope lifecycle and provenance.
#[derive(Clone, Debug, PartialEq)]
pub struct StationProduct<T> {
    pub product_id: OpaqueId,
    pub revision: Revision,
    pub lifecycle: Lifecycle,
    pub producer: String,
    pub created_utc: ProtocolTimestamp,
    pub effective_utc: ProtocolTimestamp,
    pub payload: T,
}

impl<T> StationProduct<T> {
    fn of(envelope: &ProductEnvelope, payload: T) -> Self {
        Self {
            product_id: envelope.product_id.clone(),
            revision: envelope.revision,
            lifecycle: envelope.lifecycle,
            producer: envelope.producer.component.clone(),
            created_utc: envelope.created_utc,
            effective_utc: envelope.effective_utc,
            payload,
        }
    }
}

/// Original envelope details used only by the station motion inspector.
#[derive(Clone, Debug)]
pub(crate) struct StationMotionProvenance {
    revision: Revision,
    pub producer_configuration_sha256: Sha256Hex,
    pub models: Vec<LineageReference>,
    pub response_eligibility: Option<ResponseEligibility>,
}

/// One validated private-site product with its envelope identity and provenance.
///
/// The payload is typed, but remains backend-authored configuration or explicit
/// unavailability. Nothing in this wrapper derives a site value from the map.
#[derive(Clone, Debug, PartialEq)]
pub struct SiteProduct<T> {
    pub product_id: OpaqueId,
    pub revision: Revision,
    pub producer: String,
    pub created_utc: ProtocolTimestamp,
    pub effective_utc: ProtocolTimestamp,
    pub payload: T,
}

impl<T> SiteProduct<T> {
    fn of(envelope: &ProductEnvelope, payload: T) -> Self {
        Self {
            product_id: envelope.product_id.clone(),
            revision: envelope.revision,
            producer: envelope.producer.component.clone(),
            created_utc: envelope.created_utc,
            effective_utc: envelope.effective_utc,
            payload,
        }
    }
}

#[derive(Clone, Debug)]
struct ProjectedViewport {
    payload: WaveformViewport,
    capture_parents: Vec<LineageReference>,
}

/// The typed products of one coherent backend state.
///
/// Deliberately the same shape the renderer already consumed when the console
/// built these itself. What changed is where they come from, which is the whole
/// of U0: the drawing code did not need to change to stop being a producer.
#[derive(Clone, Debug, Default)]
pub struct Projected {
    bulletin: Option<crate::jma_map::Observations>,
    /// Explicit user choice for the scalar map, keyed to the earthquake across revisions.
    pub(super) map_source: Option<String>,
    backend_mode: Option<eew_protocol::BackendMode>,
    grid: Option<Grid>,
    patches: Vec<FaultPatch>,
    arrival_fields: Vec<ArrivalField>,
    motions: Vec<GroundMotionGrid>,
    direct_nowcasts: Vec<StationProduct<eew_products::direct_motion::DirectMotionNowcast>>,
    source_predictions: Vec<StationProduct<eew_products::source_prediction::SourcePredictionField>>,
    source_intensities: Vec<StationProduct<eew_products::source_intensity::SourceIntensityField>>,
    stations: Vec<StationObservation>,
    station_motion: Vec<StationProduct<StationMotionObservation>>,
    station_motion_provenance: std::collections::BTreeMap<OpaqueId, StationMotionProvenance>,
    station_mmi: Vec<StationProduct<StationMmiObservation>>,
    post_event_reviews: Vec<StationProduct<eew_products::post_event::StationMotionReview>>,
    detections: Vec<StationProduct<DetectionCandidate>>,
    picks: Vec<StationProduct<PhasePick>>,
    lifecycle_views: Vec<LifecycleProjection>,
    decision_views: Vec<DecisionProjection>,
    current_site_decision: Option<decision::CurrentSiteProjection>,
    source_inspection: Option<site_policy::SourceInspection>,
    sites: Vec<SiteProduct<MonitoredSite>>,
    site_impacts: Vec<SiteProduct<SiteImpactUnavailable>>,
    site_motion: Vec<StationProduct<eew_products::site_motion::NominalSiteMotion>>,
    site_arrivals: Vec<StationProduct<eew_products::site_arrival::NominalSiteArrivals>>,
    /// Verified original arrival parent leases. A bound reference may have no expiry.
    replay_site_arrival_expiry: std::collections::BTreeMap<OpaqueId, Option<ProtocolTimestamp>>,
    motion_envelopes: Vec<StationProduct<eew_products::motion_envelope::NominalMotionEnvelope>>,
    site_policy: Vec<site_policy::PolicyProjection>,
    site_reviews: Vec<StationProduct<eew_backend::site::review::Review>>,
    hypocenter: Option<GeoPoint>,
    source_revisions: Vec<SourceRevision>,
    source_estimates: Vec<eew_products::source_v2::SourceRevisionV2>,
    source_magnitudes:
        Vec<StationProduct<eew_products::local_magnitude::SourceMagnitudeObservation>>,
    hypotheses: Vec<eew_products::source::EventHypothesis>,
    /// Waveform viewports, by the channel they carry.
    viewports: std::collections::BTreeMap<String, ProjectedViewport>,
    /// The open historical session, when one has been published.
    session: Option<serde_json::Value>,
    pub(super) channel_geography: Vec<crate::station_array::Epoch>,
    /// What the input link is doing, when the backend has said.
    feed: Option<eew_backend::FeedHealth>,
    development_station_health: Option<eew_backend::live_station::view::Health>,
    regional_station_monitor: Option<StationProduct<eew_backend::live_station::monitor::Monitor>>,
    regional_count_windows: Option<StationProduct<count_window::Windows>>,
    regional_count_details: Option<StationProduct<count_window::Details>>,
    regional_count_intake: Option<StationProduct<count_window::Intake>>,
    regional_vertical_motion: Option<StationProduct<vertical_motion::Details>>,
    live_waveform_support: Option<StationProduct<eew_backend::waveform::LiveWaveformSupport>>,
    /// A reviewed catalogue entry the session supplied, never a detection.
    external: Option<SourceRevision>,
    /// Products whose payload could not be decoded, by kind.
    ///
    /// Counted rather than discarded silently: a console that quietly drew
    /// less than it was sent would look like a backend that sent less.
    undecodable: Vec<EnvelopeKind>,
    /// Every product the backend holds, whatever its kind or lifecycle.
    ///
    /// The typed fields above are what this console can draw. This is what it
    /// was sent, and the difference between the two is itself information.
    ledger: Vec<HeldProduct>,
}

/// Recorded backend bookkeeping. These rows provide no geographic source.
#[derive(Clone, Debug)]
pub struct LifecycleProjection {
    pub view: LifecycleView,
    pub rows: Vec<LifecycleRow>,
}

#[derive(Clone, Debug)]
pub struct LifecycleRow {
    pub event_sequence: u64,
    pub revision: u64,
    pub state: String,
    pub change: String,
    pub supersedes_revision: Option<u64>,
    pub parents: Vec<String>,
    pub replacements: Vec<String>,
    pub evidence_refs: Vec<String>,
    pub clock_epoch: String,
    pub generated_utc: ProtocolTimestamp,
    pub generated_monotonic_nanos: u64,
    pub expiry_monotonic_nanos: u64,
}

pub(crate) mod cache;
pub(crate) mod live;

fn archive_shaking_cut_unavailable(backend: &crate::client::BackendView) -> bool {
    backend.mode == Some(eew_protocol::BackendMode::ArchiveReplay)
        && !backend.connection.is_current()
}

/// Preserve self-contained archived predictions. If the cut also carries
/// the original source, require the same current revision and exact payload.
fn replay_prediction_matches_source(
    field: &eew_products::source_prediction::SourcePredictionField,
    source_payload: Option<&serde_json::Value>,
    envelopes: &[ProductEnvelope],
) -> bool {
    use eew_products::source_v2::SourceRevisionV2;
    use sha2::{Digest, Sha256};
    let revision = u64::from(field.source.revision);
    // A retained terminal source prevents later revisions of the same ID.
    let mut originals = envelopes
        .iter()
        .filter(|product| product.product_id.as_str() == field.source.product_id);
    let Some(first) = originals.next() else {
        return true;
    };
    let Some(embedded) = source_payload.and_then(|body| serde_json::to_vec(body).ok()) else {
        return false;
    };
    format!("{:x}", Sha256::digest(&embedded)) == field.source_payload_sha256
        && std::iter::once(first).chain(originals).all(|original| {
            original.product_kind == EnvelopeKind::SourceRevision
                && original.payload_schema_version == SourceRevisionV2::SCHEMA
                && original.lifecycle.is_current()
                && original.revision.get() == revision
                && serde_json::to_vec(&original.payload).is_ok_and(|bytes| bytes == embedded)
        })
}

fn original_arrival_parent<'a>(
    envelopes: &'a [ProductEnvelope],
    parent: &eew_products::site_arrival::OriginalParent,
) -> Option<&'a ProductEnvelope> {
    use sha2::Digest;
    envelopes.iter().find(|product| {
        product.product_id.as_str() == parent.product_id
            && product.revision.get() == parent.revision
            && product.lifecycle.is_current()
            && product.payload_schema_version == parent.schema
            && serde_json::to_vec(product).is_ok_and(|bytes| {
                format!("{:x}", sha2::Sha256::digest(bytes)) == parent.envelope_sha256
            })
    })
}

/// Onset of weak shaking (intensity II): 0.17 %g, Wald et al. (1999).
pub(crate) const PERCEPTIBLE_PGA_SI: f64 = 0.0017 * 9.806_65;
/// Onset of weak shaking (intensity II): 0.1 cm/s, Wald et al. (1999).
pub(crate) const PERCEPTIBLE_PGV_SI: f64 = 0.001;
/// Station-level horizontal amplitude (~0.5 %g / ~MMI III in Worden et al.
/// 2012 California) required on corroborating stations in a multi-station
/// regional grid before Map + alert auto-displays the direct-motion field.
pub(crate) const CORROBORATION_PGA_SI: f64 = 0.05;
/// Station-level horizontal velocity (0.3 cm/s, ~MMI III in Worden et al.
/// 2012 California) required on corroborating stations in a multi-station grid.
pub(crate) const CORROBORATION_PGV_SI: f64 = 0.003;
/// Maximum surface distance between two corroborating stations for spatially
/// coherent shaking display in a multi-station network.
pub(crate) const CORROBORATION_RADIUS_KM: f64 = 150.0;

impl Projected {
    pub fn from_backend(backend: &crate::client::BackendView, now: std::time::Instant) -> Self {
        let source_now = backend.publication_monotonic_at(now);
        let mut projected = Self::from_cut(&backend.products, Some(backend), source_now);
        if backend.mode == Some(eew_protocol::BackendMode::ArchiveReplay) {
            // Bind immutable originals once per product cut. The site panel
            // checks the latest reported replay time without rehashing parents.
            projected.replay_site_arrival_expiry = projected
                .site_arrivals
                .iter()
                .filter_map(|reference| {
                    use eew_products::site_arrival::SiteReferenceClock;
                    let SiteReferenceClock::Replay {
                        evaluated_unix_nanos,
                        ..
                    } = reference.payload.clock
                    else {
                        return None;
                    };
                    let mut parents = reference.payload.sources.iter().flat_map(|source| {
                        std::iter::once(&source.source)
                            .chain(source.original_arrivals.iter().flatten())
                    });
                    let expiry = parents.try_fold(None, |earliest, parent| {
                        let original = original_arrival_parent(&backend.products, parent)?;
                        (original.effective_utc.unix_nanos() <= evaluated_unix_nanos)
                            .then(|| earliest.into_iter().chain(original.expiry_utc).min())
                    })?;
                    Some((reference.product_id.clone(), expiry))
                })
                .collect();
        }
        if archive_shaking_cut_unavailable(backend) {
            projected.motions.clear();
            projected.direct_nowcasts.clear();
            projected.source_predictions.clear();
            projected.source_intensities.clear();
            for product in &mut projected.ledger {
                if product.drawn && product.kind == EnvelopeKind::GroundMotionGrid {
                    product.drawn = false;
                    product.display_withheld_reason = Some(
                        "Shaking field unavailable until a coherent replay cut is received."
                            .to_owned(),
                    );
                }
            }
        }
        if backend.mode != Some(eew_protocol::BackendMode::LiveShadow) {
            return projected;
        }
        let mut withheld = std::collections::BTreeSet::new();
        for product in backend.products.iter() {
            if product.lifecycle.is_current()
                && matches!(
                    product.product_kind,
                    eew_protocol::ProductKind::SourceRevision
                        | eew_protocol::ProductKind::EventHypothesis
                        | eew_protocol::ProductKind::ArrivalField
                )
                && !product.payload["live_timing"].is_null()
            {
                let timing = serde_json::from_value::<eew_products::source_v2::LiveSourceTiming>(
                    product.payload["live_timing"].clone(),
                );
                let current = backend.connection.is_current()
                    && timing.is_ok_and(|timing| live::in_source_lease(&timing, source_now));
                if !current {
                    withheld.insert(product.product_id.clone());
                }
            }
        }
        if !withheld.is_empty() {
            let ledger = projected.ledger;
            let visible: Vec<_> = backend
                .products
                .iter()
                .filter(|p| !withheld.contains(&p.product_id))
                .cloned()
                .collect();
            projected = Self::from_cut(&visible, Some(backend), source_now);
            projected.ledger = ledger;
        }
        projected.source_magnitudes.retain(|product| {
            let current = live::magnitude_has_current_source(backend, &product.payload, source_now);
            if !current {
                withheld.insert(product.product_id.clone());
            }
            current
        });
        projected.direct_nowcasts.retain(|product| {
            let Some(timing) = &product.payload.live_timing else {
                return true;
            };
            let current = backend.connection == crate::client::Connection::Compatible
                && source_now.is_some_and(|mono| {
                    mono >= timing.completed_monotonic.nanos()
                        && mono < timing.expiry_monotonic.nanos()
                });
            if !current {
                withheld.insert(product.product_id.clone());
            }
            current
        });
        projected.station_motion.retain(|product| {
            let current = backend.connection == crate::client::Connection::Compatible
                && backend
                    .products
                    .iter()
                    .find(|original| original.product_id == product.product_id)
                    .and_then(live::motion_lease)
                    .is_some_and(|(published, expiry)| {
                        source_now.is_some_and(|now| now >= published && now < expiry)
                    });
            if !current {
                withheld.insert(product.product_id.clone());
            }
            current
        });
        projected.site_arrivals.retain(|product| {
            use eew_products::site_arrival::SiteReferenceClock;
            let valid = product.payload.sources.iter().all(|s| {
                std::iter::once(&s.source)
                    .chain(s.original_arrivals.iter().flatten())
                    .all(|parent| original_arrival_parent(&backend.products, parent).is_some())
            });
            let current = valid
                && match product.payload.clock {
                    SiteReferenceClock::Replay {
                        evaluated_replay_nanos,
                        ..
                    } => {
                        backend.connection.is_current()
                            && backend.clock.is_some_and(|clock| {
                                clock
                                    .replay_position_ns
                                    .is_some_and(|at| at >= evaluated_replay_nanos)
                                    && clock.data_time_utc.is_some_and(|at| {
                                        product.payload.sources.iter().all(|source| {
                                            std::iter::once(&source.source)
                                                .chain(source.original_arrivals.iter().flatten())
                                                .all(|parent| {
                                                    backend
                                                        .products
                                                        .iter()
                                                        .find(|p| {
                                                            p.product_id.as_str()
                                                                == parent.product_id
                                                        })
                                                        .is_some_and(|p| {
                                                            p.expiry_utc
                                                                .is_none_or(|expiry| at < expiry)
                                                        })
                                                })
                                        })
                                    })
                            })
                    }
                    SiteReferenceClock::Live {
                        published_monotonic,
                        expiry_monotonic,
                        ..
                    } => {
                        backend.connection == crate::client::Connection::Compatible
                            && source_now.is_some_and(|now| {
                                now >= published_monotonic.nanos()
                                    && expiry_monotonic.is_none_or(|t| now < t.nanos())
                            })
                    }
                };
            if !current {
                withheld.insert(product.product_id.clone());
            }
            current
        });
        for product in &mut projected.ledger {
            if withheld.contains(&product.product_id) {
                product.drawn = false;
                product.display_withheld_reason = Some(match product.payload_schema_version.as_str() {
                    eew_products::local_magnitude::SOURCE_MAGNITUDE_SCHEMA =>
                        "Local magnitude unavailable without its exact current source revision and display lease.",
                    _ => "Live field withheld: connection/publication boundary unavailable or display lease elapsed; delivery accuracy unqualified",
                }.to_owned());
            }
        }
        projected
    }
    pub(crate) fn site_policy_previews(&self) -> &[site_policy::PolicyProjection] {
        &self.site_policy
    }

    pub(crate) fn jma_bulletin(&self) -> Option<&crate::jma_map::Observations> {
        if self.backend_mode != Some(eew_protocol::BackendMode::ArchiveReplay) {
            return None;
        }
        let bulletin = self.bulletin.as_ref()?;
        let session = self.session()?;
        (session["jma_bulletin"]["event_id"].as_str() == Some(&bulletin.data.catalog_event_id)
            && session["external_reference"]["event_id"].as_str()
                == Some(&bulletin.data.catalog_event_id)
            && session["jma_bulletin"]["stations"].as_u64()
                == Some(bulletin.data.stations.len() as u64))
        .then_some(bulletin)
    }
    pub(crate) fn current_site_decision(
        &self,
    ) -> Option<&eew_backend::site::policy::current::CurrentSiteDecision> {
        self.current_site_decision
            .as_ref()
            .map(|current| &current.view)
    }

    pub(crate) fn current_watch_policy(
        &self,
    ) -> Option<(
        &eew_backend::site::policy::current::CurrentSiteDecision,
        eew_protocol::Sha256Hex,
    )> {
        let current = self.current_site_decision.as_ref()?;
        Some((&current.view, current.registry?))
    }

    pub(crate) fn is_live_shadow(&self) -> bool {
        self.backend_mode == Some(eew_protocol::BackendMode::LiveShadow)
            || self.development_station_health.is_some()
    }

    /// Number of original observations, including independent motion windows.
    pub(crate) fn observation_count(&self) -> usize {
        self.stations.len() + self.station_motion.len()
    }

    pub(crate) fn source_inspection(&self) -> Option<&site_policy::SourceInspection> {
        self.source_inspection.as_ref()
    }

    /// The live status counter excludes archive availability notices.
    pub(crate) fn display_withheld_count(&self) -> usize {
        if self.backend_mode == Some(eew_protocol::BackendMode::ArchiveReplay) {
            return 0;
        }
        self.ledger
            .iter()
            .filter(|product| product.display_withheld_reason.is_some())
            .count()
    }
    pub(crate) fn site_reviews(&self) -> &[StationProduct<eew_backend::site::review::Review>] {
        &self.site_reviews
    }
    /// Projects one coherent set of envelopes.
    ///
    /// Only current products are drawn. A cancelled or expired product is
    /// retained by the reducer so its absence can be explained, and drawing it
    /// would be presenting a withdrawn value as a live one.
    #[cfg(test)]
    #[must_use]
    pub fn from_envelopes(envelopes: &[ProductEnvelope]) -> Self {
        Self::from_cut(envelopes, None, None)
    }

    fn from_cut(
        envelopes: &[ProductEnvelope],
        backend: Option<&crate::client::BackendView>,
        source_now: Option<u64>,
    ) -> Self {
        let mut projected = Self {
            backend_mode: backend.and_then(|view| view.mode),
            ..Self::default()
        };
        for envelope in envelopes {
            // Recorded whatever happens to it. A withdrawn product is not drawn
            // -- that would present a retracted value as a live one -- but a
            // console that dropped it here could only show its absence, and an
            // absence with no reason is indistinguishable from a product that
            // was never sent.
            let undecodable_before = projected.undecodable.len();
            let drawn = if envelope.payload_schema_version == eew_products::jma_bulletin::SCHEMA
                && !crate::jma_map::matches_session(envelope, envelopes)
            {
                projected.undecodable.push(envelope.product_kind);
                false
            } else {
                envelope.lifecycle.is_current() && projected.draw(envelope, envelopes)
            };
            let decode_failed = projected.undecodable.len() > undecodable_before;
            projected
                .ledger
                .push(HeldProduct::of(envelope, drawn, decode_failed));
        }
        if let Some(backend) =
            backend.filter(|view| view.mode == Some(eew_protocol::BackendMode::LiveShadow))
        {
            // Bind the same-cut original and live lease before any site view
            // can consume the decoded prediction.
            let ledger = &mut projected.ledger;
            projected.source_predictions.retain(|product| {
                let current = live::prediction_has_current_source(
                    backend,
                    &product.payload,
                    source_now,
                );
                if !current
                    && let Some(held) = ledger.iter_mut().find(|row| row.product_id == product.product_id)
                {
                    held.drawn = false;
                    held.display_withheld_reason = Some(
                        "Shaking field unavailable without its exact current source revision and display lease."
                            .to_owned(),
                    );
                }
                current
            });
        }
        projected.bind_count_window_details();
        projected.bind_live_waveform_support(envelopes);
        projected.bind_site_motion(envelopes);
        projected.bind_motion_envelopes(envelopes);
        site_policy::bind(&mut projected, envelopes);
        projected.source_inspection = site_policy::bind_source_inspection(&projected, envelopes);
        if let Some(held) = projected.ledger.iter_mut().find(|entry| {
            entry.payload_schema_version == eew_backend::site::policy::source_inspection::SCHEMA
        }) {
            held.drawn = projected.source_inspection.is_some();
        }
        projected.current_site_decision = decision::project_current(&projected, envelopes);
        if let Some(held) = projected.ledger.iter_mut().find(|entry| {
            entry.payload_schema_version == eew_backend::site::policy::current::SCHEMA
        }) {
            held.drawn = projected.current_site_decision.is_some();
            held.decode_failed = !held.drawn;
        }
        projected.finish()
    }

    /// Absorbs one current envelope into the typed products, if a view takes it.
    ///
    /// Returns whether one did. A `false` here is not an error: most kinds this
    /// system will eventually publish have no view in this console yet, and
    /// saying so is the point of the ledger.
    fn draw(&mut self, envelope: &ProductEnvelope, envelopes: &[ProductEnvelope]) -> bool {
        /// Decodes a payload, recording the kind when it will not decode.
        macro_rules! decode {
            ($type:ty) => {
                match serde_json::from_value::<$type>(envelope.payload.clone()) {
                    Ok(value) => value,
                    Err(_) => {
                        self.undecodable.push(envelope.product_kind);
                        return false;
                    }
                }
            };
        }

        match envelope.product_kind {
            EnvelopeKind::StationGroundMotion
                if envelope.payload_schema_version == eew_products::jma_bulletin::SCHEMA =>
            {
                let data = decode!(eew_products::jma_bulletin::Bulletin);
                if data.validate().is_err()
                    || envelope.product_id.as_str() != eew_products::jma_bulletin::PRODUCT_ID
                    || envelope.lifecycle != eew_protocol::Lifecycle::Final
                    || envelope.revision.get() != 1
                {
                    self.undecodable.push(envelope.product_kind);
                    return false;
                }
                self.bulletin = Some(crate::jma_map::Observations::new(data));
            }
            EnvelopeKind::ExperimentalDecision
                if envelope.payload_schema_version == eew_backend::site::policy::PREVIEW_SCHEMA =>
            {
                let preview = decode!(eew_backend::site::policy::PolicyPreview);
                let Ok(owner) = preview.recorded_owner() else {
                    self.undecodable.push(envelope.product_kind);
                    return false;
                };
                if preview.product_id != envelope.product_id.as_str()
                    || preview.revision != envelope.revision.get()
                    || preview.evaluated_unix_nanos != envelope.effective_utc.unix_nanos()
                    || preview.configuration_sha256
                        != envelope.producer.configuration_sha256.to_hex()
                {
                    self.undecodable.push(envelope.product_kind);
                    return false;
                }
                self.site_policy.push(site_policy::PolicyProjection {
                    product: StationProduct::of(envelope, preview),
                    records: owner.map_or_else(Vec::new, |o| o.records().cloned().collect()),
                    bound_rows: Vec::new(),
                    original_evaluations: None,
                    original_evaluation_indices: std::collections::BTreeMap::new(),
                });
            }
            EnvelopeKind::ArrivalField => {
                let field = decode!(ArrivalField);
                self.grid.get_or_insert_with(|| field.grid.clone());
                self.arrival_fields.push(field);
            }
            EnvelopeKind::GroundMotionGrid
                if matches!(
                    envelope.payload_schema_version.as_str(),
                    eew_products::direct_motion::SCHEMA | eew_products::direct_motion::LIVE_SCHEMA
                ) =>
            {
                let frame = decode!(eew_products::direct_motion::DirectMotionNowcast);
                if frame.validate().is_err()
                    || frame.schema_version != envelope.payload_schema_version
                    || frame.product_id != envelope.product_id.as_str()
                    || frame.revision != envelope.revision.get()
                    || frame.configuration_sha256 != envelope.producer.configuration_sha256.to_hex()
                    || frame.available_at_unix_nanos != envelope.created_utc.unix_nanos()
                    || envelope.expiry_utc.map(|v| v.unix_nanos()) != Some(frame.expiry_unix_nanos)
                {
                    self.undecodable.push(envelope.product_kind);
                    return false;
                }
                self.direct_nowcasts
                    .push(StationProduct::of(envelope, frame));
            }
            EnvelopeKind::GroundMotionGrid
                if envelope.payload_schema_version
                    == eew_products::source_prediction::FIELD_SCHEMA =>
            {
                let field = decode!(eew_products::source_prediction::SourcePredictionField);
                let source_id = format!("{}:{}", field.source.product_id, field.source.revision);
                let parent_bound = envelope.lineage.iter().any(|r| {
                    r.kind == eew_protocol::LineageKind::Product
                        && r.id.as_str() == source_id
                        && r.sha256
                            .as_ref()
                            .is_some_and(|h| h.to_hex() == field.source_payload_sha256)
                });
                let source_bound = if field.source.live_timing.is_some() {
                    self.backend_mode == Some(eew_protocol::BackendMode::LiveShadow)
                } else {
                    replay_prediction_matches_source(
                        &field,
                        envelope.payload.get("source"),
                        envelopes,
                    )
                };
                if field.product_id != envelope.product_id.as_str()
                    || u64::from(field.revision) != envelope.revision.get()
                    || field.configuration_sha256 != envelope.producer.configuration_sha256.to_hex()
                    || !parent_bound
                    || !source_bound
                    || field.validate().is_err()
                    || eew_source::ground_motion::validate_field_values(&field).is_err()
                {
                    self.undecodable.push(envelope.product_kind);
                    return false;
                }
                self.source_predictions
                    .push(StationProduct::of(envelope, field));
            }
            EnvelopeKind::GroundMotionGrid
                if envelope.payload_schema_version
                    == eew_products::source_intensity::FIELD_SCHEMA =>
            {
                use sha2::{Digest, Sha256};
                let field = decode!(eew_products::source_intensity::SourceIntensityField);
                let parent = &field.input_prediction;
                let parent_id = format!("{}:{}", parent.product_id, parent.revision);
                let parent_bound = envelope.lineage.iter().any(|r| {
                    r.kind == eew_protocol::LineageKind::Product
                        && r.id.as_str() == parent_id
                        && r.sha256
                            .as_ref()
                            .is_some_and(|h| h.to_hex() == field.input_prediction_payload_sha256)
                });
                let parent_payload_matches = envelope
                    .payload
                    .get("input_prediction")
                    .and_then(|payload| serde_json::to_vec(payload).ok())
                    .is_some_and(|embedded| {
                        format!("{:x}", Sha256::digest(&embedded))
                            == field.input_prediction_payload_sha256
                            && envelopes
                                .iter()
                                .filter(|original| {
                                    original.product_kind == EnvelopeKind::GroundMotionGrid
                                        && original.payload_schema_version
                                            == eew_products::source_prediction::FIELD_SCHEMA
                                        && original.product_id.as_str() == parent.product_id
                                })
                                .all(|original| {
                                    original.lifecycle.is_current()
                                        && original.revision.get() == u64::from(parent.revision)
                                        && serde_json::to_vec(&original.payload)
                                            .is_ok_and(|bytes| bytes == embedded)
                                })
                    });
                if field.validate().is_err()
                    || field.product_id != envelope.product_id.as_str()
                    || u64::from(field.revision) != envelope.revision.get()
                    || field.configuration_sha256 != envelope.producer.configuration_sha256.to_hex()
                    || !parent_bound
                    || !parent_payload_matches
                    // Live source publication does not emit a converted MMI child.
                    || parent.source.live_timing.is_some()
                    || !replay_prediction_matches_source(
                        parent,
                        envelope.payload.pointer("/input_prediction/source"),
                        envelopes,
                    )
                    || eew_source::ground_motion::validate_field_values(parent).is_err()
                {
                    self.undecodable.push(envelope.product_kind);
                    return false;
                }
                self.source_intensities
                    .push(StationProduct::of(envelope, field));
            }
            EnvelopeKind::GroundMotionGrid => {
                let motion = decode!(GroundMotionGrid);
                self.grid.get_or_insert_with(|| motion.grid.clone());
                self.motions.push(motion);
            }
            EnvelopeKind::StationGroundMotion
                if envelope.payload_schema_version == eew_products::post_event::SCHEMA =>
            {
                use sha2::{Digest, Sha256};
                let review = decode!(eew_products::post_event::StationMotionReview);
                let inputs_match = [&review.pga, &review.pgv]
                    .into_iter()
                    .flatten()
                    .all(|peak| {
                        serde_json::to_value(&peak.input)
                            .ok()
                            .and_then(|payload| serde_json::to_vec(&payload).ok())
                            .is_some_and(|bytes| {
                                format!("{:x}", Sha256::digest(bytes)) == peak.input_payload_sha256
                            })
                    });
                if review.validate().is_err()
                    || !inputs_match
                    || review.product_id != envelope.product_id.as_str()
                    || envelope.lifecycle != Lifecycle::Final
                    || envelope.revision != Revision::FIRST
                    || envelope.expiry_utc.is_some()
                    || review.available_at_utc != envelope.created_utc.utc()
                    || envelope.effective_utc != envelope.created_utc
                {
                    self.undecodable.push(envelope.product_kind);
                    return false;
                }
                self.post_event_reviews
                    .push(StationProduct::of(envelope, review));
            }
            EnvelopeKind::StationGroundMotion
                if envelope.payload_schema_version == STATION_MMI_SCHEMA =>
            {
                let mmi = decode!(StationMmiObservation);
                if mmi.validate().is_err()
                    || mmi.observation_id != envelope.product_id.as_str()
                    || mmi.input_motion.available_at_utc != envelope.created_utc.utc()
                {
                    self.undecodable.push(envelope.product_kind);
                    return false;
                }
                self.station_mmi.push(StationProduct::of(envelope, mmi));
            }
            EnvelopeKind::StationGroundMotion
                if envelope.payload_schema_version == STATION_MOTION_SCHEMA =>
            {
                let motion = decode!(StationMotionObservation);
                if motion.validate().is_err()
                    || motion.observation_id != envelope.product_id.as_str()
                    || motion.available_at_utc != envelope.created_utc.utc()
                {
                    self.undecodable.push(envelope.product_kind);
                    return false;
                }
                let _previous = self.station_motion_provenance.insert(
                    envelope.product_id.clone(),
                    StationMotionProvenance {
                        revision: envelope.revision,
                        producer_configuration_sha256: envelope.producer.configuration_sha256,
                        models: envelope
                            .lineage
                            .iter()
                            .filter(|parent| parent.kind == LineageKind::Model)
                            .cloned()
                            .collect(),
                        response_eligibility: ResponseEligibility::from_payload(
                            &envelope.payload,
                            &motion,
                        ),
                    },
                );
                self.station_motion
                    .push(StationProduct::of(envelope, motion));
            }
            EnvelopeKind::StationGroundMotion => {
                self.stations.push(decode!(StationObservation));
            }
            EnvelopeKind::WaveformViewport => {
                let viewport = decode!(WaveformViewport);
                self.viewports.insert(
                    viewport.canonical_source.clone(),
                    ProjectedViewport {
                        payload: viewport,
                        capture_parents: envelope
                            .lineage
                            .iter()
                            .filter(|parent| parent.kind == LineageKind::CaptureSegment)
                            .cloned()
                            .collect(),
                    },
                );
            }
            // The session travels as its own schema rather than a typed
            // product: what a console shows about it is provenance, and
            // giving it a Rust type here would mean this crate had an
            // opinion about a contract the backend owns.
            EnvelopeKind::HistoricalSession => {
                self.channel_geography = envelope
                    .payload
                    .get("channel_geography")
                    .and_then(|entries| serde_json::from_value(entries.clone()).ok())
                    .unwrap_or_default();
                self.session = Some(envelope.payload.clone());
            }
            EnvelopeKind::EventHypothesis
                if envelope.payload_schema_version == "eew.product.event-hypothesis/1" =>
            {
                self.hypotheses
                    .push(decode!(eew_products::source::EventHypothesis));
            }
            EnvelopeKind::SourceRevision
                if envelope.payload_schema_version
                    == eew_products::local_magnitude::SOURCE_MAGNITUDE_SCHEMA =>
            {
                let magnitude = decode!(eew_products::local_magnitude::SourceMagnitudeObservation);
                if magnitude.validate().is_err()
                    || magnitude.product_id != envelope.product_id.as_str()
                    || u64::from(magnitude.source_revision) != envelope.revision.get()
                    || magnitude.available_at_unix_nanos != envelope.created_utc.utc().unix_nanos()
                {
                    self.undecodable.push(envelope.product_kind);
                    return false;
                }
                self.source_magnitudes
                    .push(StationProduct::of(envelope, magnitude));
            }
            EnvelopeKind::SourceRevision => {
                if matches!(
                    envelope.payload_schema_version.as_str(),
                    eew_products::source_v2::SourceRevisionV2::SCHEMA
                        | eew_products::source_v2::SourceRevisionV2::LIVE_SCHEMA
                ) {
                    let source = decode!(eew_products::source_v2::SourceRevisionV2);
                    if source.validate().is_err() {
                        self.undecodable.push(envelope.product_kind);
                        return false;
                    }
                    self.source_estimates.push(source);
                    return true;
                }
                let source = decode!(SourceRevision);
                // Which kind of source this is comes from its own geometry,
                // not from where it arrived or what it is called. An external
                // reviewed answer and a system one must never be told apart by
                // a naming convention that a refactor could break.
                if matches!(
                    source.geometry,
                    SourceGeometry::ExternalReviewedSource { .. }
                ) {
                    self.external = Some(source.clone());
                } else {
                    self.hypocenter = source.geometry.hypocenter().cloned();
                }
                self.source_revisions.push(source);
            }
            EnvelopeKind::RuptureProgress => {
                self.patches = decode!(Vec<FaultPatch>);
            }
            // Accepted and recorded, with no view yet. These are the kinds
            // campaign section 9.1 requires the client to hold: detections,
            // picks, hypotheses, magnitude state, intensity, and experimental
            // decisions, plus the health kinds that are status rather than
            // geography. A product that arrives here is listed with its
            // revision and lifecycle, which is what "accepted without another
            // architecture" has to mean before there is science to draw.
            // The input link, typed: campaign section 9.2 requires it visible,
            // and a panel that has to reach into an untyped payload for every
            // field would drift from the contract without failing.
            EnvelopeKind::FeedHealth => {
                self.feed = Some(decode!(eew_backend::FeedHealth));
            }
            EnvelopeKind::StationState
                if envelope.payload_schema_version
                    == eew_backend::live_station::monitor::SCHEMA =>
            {
                let monitor = decode!(eew_backend::live_station::monitor::Monitor);
                if envelope.product_id.as_str() != eew_backend::live_station::monitor::PRODUCT_ID
                    || monitor.validate().is_err()
                {
                    self.undecodable.push(envelope.product_kind);
                    return false;
                }
                self.regional_station_monitor = Some(StationProduct::of(envelope, monitor));
            }
            EnvelopeKind::StationState
                if envelope.payload_schema_version == vertical_motion::SCHEMA =>
            {
                let details = decode!(vertical_motion::Details);
                if envelope.product_id.as_str() != vertical_motion::PRODUCT_ID
                    || details.schema_version != envelope.payload_schema_version
                    || !details.valid()
                {
                    self.undecodable.push(envelope.product_kind);
                    return false;
                }
                self.regional_vertical_motion = Some(StationProduct::of(envelope, details));
            }
            EnvelopeKind::StationState
                if envelope.payload_schema_version == count_window::SCHEMA
                    || envelope.payload_schema_version == count_window::SCHEMA_V1 =>
            {
                let windows = decode!(count_window::Windows);
                if envelope.product_id.as_str() != count_window::PRODUCT_ID
                    || windows.schema_version != envelope.payload_schema_version
                    || !windows.valid()
                    || windows.capture_parents() != envelope.lineage
                {
                    self.undecodable.push(envelope.product_kind);
                    return false;
                }
                self.regional_count_windows = Some(StationProduct::of(envelope, windows));
            }
            EnvelopeKind::StationState
                if envelope.payload_schema_version == count_window::DETAILS_SCHEMA
                    || envelope.payload_schema_version == count_window::DETAILS_SCHEMA_V1 =>
            {
                let details = decode!(count_window::Details);
                let same_cut = [
                    (
                        eew_backend::live_station::monitor::PRODUCT_ID,
                        eew_backend::live_station::monitor::SCHEMA,
                    ),
                    (count_window::PRODUCT_ID, details.windows_schema()),
                ]
                .iter()
                .all(|(id, schema)| {
                    envelopes.iter().any(|parent| {
                        parent.product_id.as_str() == *id
                            && parent.product_kind == EnvelopeKind::StationState
                            && parent.payload_schema_version == *schema
                            && parent.lifecycle.is_current()
                            && parent.revision == envelope.revision
                            && parent.created_utc == envelope.created_utc
                            && parent.effective_utc == envelope.effective_utc
                            && parent.producer == envelope.producer
                    })
                });
                if envelope.product_id.as_str() != count_window::DETAILS_PRODUCT_ID
                    || details.schema_version != envelope.payload_schema_version
                    || !details.valid()
                    || details.capture_parents() != envelope.lineage
                    || !same_cut
                    || self
                        .backend_mode
                        .is_some_and(|mode| mode != eew_protocol::BackendMode::LiveShadow)
                {
                    self.undecodable.push(envelope.product_kind);
                    return false;
                }
                self.regional_count_details = Some(StationProduct::of(envelope, details));
            }
            EnvelopeKind::StationState
                if envelope.payload_schema_version == count_window::INTAKE_SCHEMA =>
            {
                let intake = decode!(count_window::Intake);
                let same_cut = envelopes.iter().any(|parent| {
                    parent.product_id.as_str() == eew_backend::live_station::monitor::PRODUCT_ID
                        && parent.product_kind == EnvelopeKind::StationState
                        && parent.payload_schema_version
                            == eew_backend::live_station::monitor::SCHEMA
                        && parent.lifecycle.is_current()
                        && parent.revision == envelope.revision
                        && parent.created_utc == envelope.created_utc
                        && parent.effective_utc == envelope.effective_utc
                        && parent.producer == envelope.producer
                });
                if envelope.product_id.as_str() != count_window::INTAKE_PRODUCT_ID
                    || !intake.valid()
                    || intake.capture_parents() != envelope.lineage
                    || !same_cut
                    || self
                        .backend_mode
                        .is_some_and(|mode| mode != eew_protocol::BackendMode::LiveShadow)
                {
                    self.undecodable.push(envelope.product_kind);
                    return false;
                }
                self.regional_count_intake = Some(StationProduct::of(envelope, intake));
            }
            EnvelopeKind::StationState
                if envelope.payload_schema_version
                    == eew_backend::waveform::LIVE_WAVEFORM_SUPPORT_SCHEMA =>
            {
                let support = decode!(eew_backend::waveform::LiveWaveformSupport);
                if envelope.product_id.as_str()
                    != eew_backend::waveform::LIVE_WAVEFORM_SUPPORT_PRODUCT_ID
                    || !support.valid()
                {
                    self.undecodable.push(envelope.product_kind);
                    return false;
                }
                self.live_waveform_support = Some(StationProduct::of(envelope, support));
            }
            EnvelopeKind::StationState
                if matches!(
                    envelope.payload_schema_version.as_str(),
                    eew_backend::live_station::view::SCHEMA
                        | eew_backend::live_station::view::MOTION_SCHEMA
                        | eew_backend::live_station::view::NOWCAST_SCHEMA
                        | eew_backend::live_station::view::SOURCE_SCHEMA
                ) =>
            {
                let health = decode!(eew_backend::live_station::view::Health);
                if health.validate().is_err() {
                    self.undecodable.push(envelope.product_kind);
                    return false;
                }
                self.development_station_health = Some(health);
            }
            EnvelopeKind::DiagnosticEvent
                if envelope.payload_schema_version == LIFECYCLE_VIEW_SCHEMA =>
            {
                let view = decode!(LifecycleView);
                let owner = match view.recorded_owner() {
                    Ok(owner) => owner,
                    Err(_) => {
                        self.undecodable.push(envelope.product_kind);
                        return false;
                    }
                };
                let rows = owner.as_ref().map_or_else(Vec::new, |owner| {
                    owner
                        .records()
                        .map(|record| LifecycleRow {
                            event_sequence: record.identity.event_id.sequence,
                            revision: record.identity.revision,
                            state: format!("{:?}", record.state),
                            change: format!("{:?}", record.change),
                            supersedes_revision: record.supersedes_revision,
                            parents: record
                                .parents
                                .iter()
                                .map(|item| {
                                    format!(
                                        "event {} / revision {}",
                                        item.event_id.sequence, item.revision
                                    )
                                })
                                .collect(),
                            replacements: record
                                .replacements
                                .iter()
                                .map(|item| {
                                    format!(
                                        "event {} / revision {}",
                                        item.event_id.sequence, item.revision
                                    )
                                })
                                .collect(),
                            evidence_refs: record
                                .evidence_refs
                                .iter()
                                .map(|hash| hash.to_hex())
                                .collect(),
                            clock_epoch: record.clock_epoch_sha256.to_hex(),
                            generated_utc: ProtocolTimestamp::from_utc(
                                record.generated_at_utc.utc(),
                            ),
                            generated_monotonic_nanos: record.generated_at_monotonic.nanos(),
                            expiry_monotonic_nanos: record.expires_at_monotonic.nanos(),
                        })
                        .collect()
                });
                self.lifecycle_views
                    .push(LifecycleProjection { view, rows });
            }
            EnvelopeKind::DiagnosticEvent
                if envelope.payload_schema_version
                    == eew_backend::decision::DECISION_VIEW_SCHEMA =>
            {
                match decision::project(envelope) {
                    Ok(projection) => self.decision_views.push(projection),
                    Err(()) => {
                        self.undecodable.push(envelope.product_kind);
                        return false;
                    }
                }
            }
            EnvelopeKind::DetectionObservation => {
                let candidate = decode!(DetectionCandidate);
                if candidate.schema_version != envelope.payload_schema_version
                    || candidate.validate().is_err()
                {
                    self.undecodable.push(envelope.product_kind);
                    return false;
                }
                self.detections
                    .push(StationProduct::of(envelope, candidate));
            }
            EnvelopeKind::PhasePick => {
                let pick = decode!(PhasePick);
                if pick.schema_version != envelope.payload_schema_version
                    || pick.validate().is_err()
                {
                    self.undecodable.push(envelope.product_kind);
                    return false;
                }
                self.picks.push(StationProduct::of(envelope, pick));
            }
            EnvelopeKind::MonitoredSiteState => {
                let site = decode!(MonitoredSite);
                if envelope.payload_schema_version != MONITORED_SITE_STATE_SCHEMA
                    || site.schema_version != envelope.payload_schema_version
                    || site.revision != envelope.revision
                    || site.validate().is_err()
                {
                    self.undecodable.push(envelope.product_kind);
                    return false;
                }
                self.sites.push(SiteProduct::of(envelope, site));
            }
            EnvelopeKind::SiteImpact
                if envelope.payload_schema_version == eew_products::site_arrival::SCHEMA =>
            {
                let reference = decode!(eew_products::site_arrival::NominalSiteArrivals);
                if reference.validate().is_err()
                    || reference.product_id != envelope.product_id.as_str()
                    || reference.revision != envelope.revision.get()
                {
                    return false;
                }
                self.site_arrivals
                    .push(StationProduct::of(envelope, reference));
            }
            EnvelopeKind::SiteImpact
                if envelope.payload_schema_version == eew_products::site_motion::SCHEMA =>
            {
                let reference = decode!(eew_products::site_motion::NominalSiteMotion);
                if reference.validate().is_err()
                    || reference.product_id != envelope.product_id.as_str()
                    || reference.revision != envelope.revision.get()
                    || reference.evaluated_unix_nanos != envelope.effective_utc.unix_nanos()
                    || envelope.expiry_utc.map(|t| t.unix_nanos())
                        != reference
                            .tracks
                            .iter()
                            .filter_map(|t| t.parent_expiry_unix_nanos)
                            .filter(|t| *t > reference.evaluated_unix_nanos)
                            .min()
                {
                    self.undecodable.push(envelope.product_kind);
                    return false;
                }
                self.site_motion
                    .push(StationProduct::of(envelope, reference));
            }
            EnvelopeKind::SiteImpact
                if envelope.payload_schema_version == eew_products::motion_envelope::SCHEMA =>
            {
                let value = decode!(eew_products::motion_envelope::NominalMotionEnvelope);
                if value.validate().is_err()
                    || value.product_id != envelope.product_id.as_str()
                    || value.revision != envelope.revision.get()
                    || value.evaluated_unix_nanos != envelope.effective_utc.unix_nanos()
                    || value.reference_expiry_unix_nanos
                        != envelope.expiry_utc.map(|t| t.unix_nanos())
                    || value.configuration_sha256 != envelope.producer.configuration_sha256.to_hex()
                {
                    self.undecodable.push(envelope.product_kind);
                    return false;
                }
                self.motion_envelopes
                    .push(StationProduct::of(envelope, value));
            }
            EnvelopeKind::SiteImpact
                if envelope.payload_schema_version == eew_backend::site::review::SCHEMA =>
            {
                match eew_backend::site::review::Review::from_envelope(envelope) {
                    Ok(review) => self.site_reviews.push(StationProduct::of(envelope, review)),
                    Err(_) => {
                        self.undecodable.push(envelope.product_kind);
                        return false;
                    }
                }
            }
            EnvelopeKind::SiteImpact
                if envelope.payload_schema_version
                    == eew_backend::site::policy::source_inspection::SCHEMA =>
            {
                // The inspection is joined to all four original parents below.
                return false;
            }
            EnvelopeKind::SiteImpact => {
                let impact = decode!(SiteImpactUnavailable);
                if envelope.payload_schema_version != SITE_IMPACT_UNAVAILABLE_SCHEMA
                    || impact.schema_version != envelope.payload_schema_version
                    || impact.product_id != envelope.product_id.as_str()
                    || impact.site_revision != envelope.revision.get()
                    || impact.validate().is_err()
                {
                    self.undecodable.push(envelope.product_kind);
                    return false;
                }
                self.site_impacts.push(SiteProduct::of(envelope, impact));
            }
            EnvelopeKind::ServiceHealth
            | EnvelopeKind::StationState
            | EnvelopeKind::ChannelState
            | EnvelopeKind::EventHypothesis
            | EnvelopeKind::IntensityGrid
            | EnvelopeKind::ExperimentalDecision
            | EnvelopeKind::DiagnosticEvent => return false,
        }
        true
    }

    fn bind_live_waveform_support(&mut self, envelopes: &[ProductEnvelope]) {
        use eew_backend::{
            live_station::{monitor, view},
            waveform::LIVE_WAVEFORM_SUPPORT_PRODUCT_ID,
        };
        let Some(support) = &self.live_waveform_support else {
            return;
        };
        let anchor_id = if self.regional_station_monitor.is_some() {
            monitor::PRODUCT_ID
        } else {
            view::PRODUCT_ID
        };
        let current_station_product = |id: &str| {
            envelopes.iter().find(|e| {
                e.product_id.as_str() == id
                    && e.product_kind == EnvelopeKind::StationState
                    && e.lifecycle.is_current()
            })
        };
        let same_cut = current_station_product(anchor_id)
            .zip(current_station_product(LIVE_WAVEFORM_SUPPORT_PRODUCT_ID))
            .is_some_and(|(anchor, envelope)| {
                anchor.revision == envelope.revision
                    && anchor.created_utc == envelope.created_utc
                    && anchor.effective_utc == envelope.effective_utc
                    && anchor.producer == envelope.producer
            });
        let configured: std::collections::BTreeSet<_> = self
            .live_station_healths()
            .flat_map(|health| health.configured_sources.iter())
            .collect();
        if same_cut
            && support
                .payload
                .channels
                .iter()
                .all(|channel| configured.contains(&channel.canonical_source))
        {
            return;
        }
        self.live_waveform_support = None;
        self.undecodable.push(EnvelopeKind::StationState);
        if let Some(row) = self
            .ledger
            .iter_mut()
            .find(|row| row.product_id.as_str() == LIVE_WAVEFORM_SUPPORT_PRODUCT_ID)
        {
            row.drawn = false;
            row.decode_failed = true;
        }
    }

    fn bind_site_motion(&mut self, envelopes: &[ProductEnvelope]) {
        use eew_products::site_motion::PointResult;
        use sha2::{Digest, Sha256};
        let by_id: std::collections::BTreeMap<_, _> = envelopes
            .iter()
            .map(|e| (e.product_id.as_str(), e))
            .collect();
        let mut hashes = std::collections::BTreeMap::new();
        for reference in std::mem::take(&mut self.site_motion) {
            let p = &reference.payload;
            let current_parent_ids: std::collections::BTreeSet<_> = envelopes
                .iter()
                .filter(|e| {
                    matches!(
                        e.payload_schema_version.as_str(),
                        eew_products::source_prediction::FIELD_SCHEMA
                            | eew_products::source_intensity::FIELD_SCHEMA
                            | eew_products::direct_motion::SCHEMA
                    ) && e.lifecycle.is_current()
                        && e.expiry_utc
                            .is_none_or(|t| t.unix_nanos() > p.evaluated_unix_nanos)
                })
                .map(|e| e.product_id.as_str())
                .collect();
            let set_matches = p.parent_count == current_parent_ids.len()
                && (p.state != eew_products::site_motion::ReferenceState::TracksEvaluated
                    || p.tracks
                        .iter()
                        .map(|t| t.parent_product_id.as_str())
                        .collect::<std::collections::BTreeSet<_>>()
                        == current_parent_ids);
            let site_point = self
                .sites
                .iter()
                .map(|s| &s.payload)
                .find(|s| {
                    s.site_id.as_str() == p.site_id
                        && s.revision.get() == p.site_revision
                        && s.horizontal_uncertainty_metres
                            == p.horizontal_coordinate_uncertainty_metres
                        && (s.active
                            || p.state == eew_products::site_motion::ReferenceState::SiteInactive)
                })
                .and_then(|s| GeoPoint::new(s.latitude_degrees, s.longitude_degrees, 0.0).ok());
            let parents_match = p.tracks.iter().all(|t| {
                let Some(e) = by_id.get(t.parent_product_id.as_str()) else {
                    return false;
                };
                let hash = hashes
                    .entry(t.parent_product_id.clone())
                    .or_insert_with(|| {
                        serde_json::to_vec(&e.payload)
                            .map(|bytes| format!("{:x}", Sha256::digest(bytes)))
                            .unwrap_or_default()
                    });
                let computed = !matches!(t.result, PointResult::Unavailable { .. });
                let original_measure =
                    if t.parent_schema == eew_products::source_intensity::FIELD_SCHEMA {
                        e.payload.pointer("/input_prediction/measure").cloned()
                    } else if t.parent_schema == eew_products::direct_motion::SCHEMA {
                        e.payload
                            .get("measure")
                            .map(|m| serde_json::json!({"measure":m}))
                    } else {
                        e.payload.get("measure").cloned()
                    }
                    .and_then(|v| {
                        serde_json::from_value::<eew_products::source_prediction::Measure>(v).ok()
                    });
                e.revision.get() == t.parent_revision
                    && e.payload_schema_version == t.parent_schema
                    && *hash == t.parent_payload_sha256
                    && original_measure == Some(t.measure)
                    && e.expiry_utc.map(|v| v.unix_nanos()) == t.parent_expiry_unix_nanos
                    && e.payload
                        .get("configuration_sha256")
                        .and_then(serde_json::Value::as_str)
                        == Some(t.parent_configuration_sha256.as_str())
                    && (!computed
                        || (e.lifecycle.is_current()
                            && e.effective_utc.unix_nanos() <= p.evaluated_unix_nanos
                            && self.ledger.iter().any(|l| {
                                l.product_id == e.product_id && l.drawn && !l.decode_failed
                            })))
                    && site_point.as_ref().is_some_and(|point| {
                        self.site_track_matches_point(t, point, p.evaluated_unix_nanos)
                    })
            });
            if site_point.is_some() && parents_match && set_matches {
                self.site_motion.push(reference);
            } else {
                self.undecodable.push(EnvelopeKind::SiteImpact);
                if let Some(row) = self
                    .ledger
                    .iter_mut()
                    .find(|l| l.product_id == reference.product_id)
                {
                    row.drawn = false;
                    row.decode_failed = true;
                }
            }
        }
        self.site_motion
            .sort_by(|a, b| a.product_id.cmp(&b.product_id));
    }

    fn site_track_matches_point(
        &self,
        track: &eew_products::site_motion::MotionTrack,
        point: &GeoPoint,
        evaluated_unix_nanos: i64,
    ) -> bool {
        use eew_products::{direct_motion, site_motion::PointResult, source_intensity};
        use eew_source::ground_motion;

        let is_parent = |id: &OpaqueId, revision: Revision| {
            id.as_str() == track.parent_product_id && revision.get() == track.parent_revision
        };
        match &track.result {
            PointResult::SourceMotion { cell } => self
                .source_predictions
                .iter()
                .find(|field| is_parent(&field.product_id, field.revision))
                .and_then(|field| {
                    let p = &field.payload;
                    ground_motion::predict_point(&p.config, &p.source, point, p.measure).ok()
                })
                .is_some_and(|expected| ground_motion::matches_point_prediction(cell, &expected)),
            PointResult::SourceMmi { cell } => self
                .source_mmi_at_site(track, point)
                .is_some_and(|expected| source_intensity::matches_conversion(cell, &expected)),
            PointResult::DirectMotion { cell } => self
                .direct_nowcasts
                .iter()
                .find(|field| is_parent(&field.product_id, field.revision))
                .and_then(|field| {
                    let f = &field.payload;
                    direct_motion::compute_points(
                        &f.config,
                        f.measure,
                        evaluated_unix_nanos,
                        &f.inputs,
                        f.include_mmi,
                        std::slice::from_ref(point),
                    )
                    .ok()
                })
                .and_then(|mut cells| cells.pop())
                .is_some_and(|expected| direct_motion::matches_computed_cell(cell, &expected)),
            PointResult::Unavailable { .. } => true,
        }
    }

    fn source_mmi_at_site(
        &self,
        track: &eew_products::site_motion::MotionTrack,
        point: &GeoPoint,
    ) -> Option<eew_products::source_intensity::IntensityCell> {
        let field = self.source_intensities.iter().find(|field| {
            field.product_id.as_str() == track.parent_product_id
                && field.revision.get() == track.parent_revision
        })?;
        let prediction = &field.payload.input_prediction;
        let motion = eew_source::ground_motion::predict_point(
            &prediction.config,
            &prediction.source,
            point,
            prediction.measure,
        )
        .ok()?;
        eew_products::source_intensity::convert_point_cell(
            &prediction.source,
            prediction.measure,
            &motion,
        )
        .ok()
    }

    fn bind_motion_envelopes(&mut self, envelopes: &[ProductEnvelope]) {
        use eew_products::{
            motion_envelope::{self, EnvelopeState, SourceUse},
            site_motion::PointResult,
            source::{MagnitudeEstimate, SourceGeometry},
        };
        use sha2::{Digest, Sha256};
        for envelope in std::mem::take(&mut self.motion_envelopes) {
            let p = &envelope.payload;
            let reference = self.site_motion.iter().find(|r| {
                r.product_id.as_str() == p.reference_product_id
                    && r.revision.get() == p.reference_revision
            });
            let raw = envelopes.iter().find(|r| {
                r.product_id.as_str() == p.reference_product_id
                    && r.revision.get() == p.reference_revision
            });
            let valid = reference.zip(raw).is_some_and(|(reference, raw)| {
                let r = &reference.payload;
                let hash = serde_json::to_vec(&raw.payload)
                    .map(|v| format!("{:x}", Sha256::digest(v)))
                    .unwrap_or_default();
                if hash != p.reference_payload_sha256
                    || r.site_id != p.site_id
                    || r.site_revision != p.site_revision
                    || r.evaluated_unix_nanos != p.evaluated_unix_nanos
                    || r.evaluated_replay_nanos != p.evaluated_replay_nanos
                    || r.state != p.reference_state
                    || raw.expiry_utc.map(|t| t.unix_nanos()) != p.reference_expiry_unix_nanos
                {
                    return false;
                }
                let mut config_hash = Sha256::new();
                config_hash.update(b"eew-nominal-motion-envelope-config/1\0");
                config_hash.update(
                    eew_products::source_intensity::COMPONENT_COEFFICIENT_BITS_SHA256.as_bytes(),
                );
                if p.config.include_mmi {
                    config_hash.update(
                        eew_products::intensity::WORDEN_BILINEAR_COEFFICIENT_BITS_SHA256.as_bytes(),
                    );
                }
                let Ok(bytes) = serde_json::to_vec(&p.config) else {
                    return false;
                };
                config_hash.update(bytes);
                if format!("{:x}", config_hash.finalize()) != p.configuration_sha256 {
                    return false;
                }
                let candidates = motion_envelope::pair_indices(r);
                if p.candidate_pair_count != candidates.len() {
                    return false;
                }
                if p.state != EnvelopeState::Evaluated {
                    return true;
                }
                if p.pairs
                    .iter()
                    .map(|pair| {
                        (
                            pair.measure,
                            pair.source_track_index,
                            pair.direct_track_index,
                        )
                    })
                    .collect::<Vec<_>>()
                    != candidates
                {
                    return false;
                }
                p.pairs.iter().all(|pair| {
                    let direct = pair
                        .direct_track_index
                        .and_then(|i| match &r.tracks[i].result {
                            PointResult::DirectMotion { cell } => cell.value_si,
                            _ => None,
                        });
                    if direct != pair.direct_value_si {
                        return false;
                    }
                    let Some(index) = pair.source_track_index else {
                        return pair.source_component_conversion.is_none()
                            && pair.source_use == SourceUse::NotSubmitted;
                    };
                    let track = &r.tracks[index];
                    let PointResult::SourceMotion { cell } = &track.result else {
                        return pair.source_component_conversion.is_none()
                            && pair.source_use == SourceUse::InputUnavailable;
                    };
                    let Some(prediction) = &cell.prediction else {
                        return pair.source_component_conversion.is_none()
                            && pair.source_use == SourceUse::InputUnavailable;
                    };
                    let Some(field) = self.source_predictions.iter().find(|f| {
                        f.product_id.as_str() == track.parent_product_id
                            && f.revision.get() == track.parent_revision
                    }) else {
                        return false;
                    };
                    let source = &field.payload.source;
                    let mw = match &source.magnitude {
                        MagnitudeEstimate::Calibrated { value, scale, .. }
                        | MagnitudeEstimate::ProvisionalUncalibrated { value, scale, .. }
                            if scale == "Mw" && (5.0..=8.0).contains(value) =>
                        {
                            Some(*value)
                        }
                        _ => None,
                    };
                    let rrup = match &source.geometry {
                        SourceGeometry::PointSource { hypocenter } => cell
                            .point_surface_projection_distance_km
                            .map(|d| d.hypot(hypocenter.depth_km())),
                        _ => None,
                    };
                    let conversion = mw.zip(rrup).and_then(|(mw, d)| {
                        eew_products::source_intensity::convert_component(
                            track.measure,
                            prediction.median_si,
                            mw,
                            d,
                        )
                        .ok()
                    });
                    match conversion {
                        Some(conversion) => {
                            pair.source_component_conversion.as_ref() == Some(&conversion)
                                && pair.source_use == SourceUse::Converted
                        }
                        None => {
                            pair.source_component_conversion.is_none()
                                && pair.source_use == SourceUse::ConversionRefused
                        }
                    }
                })
            });
            if valid {
                self.motion_envelopes.push(envelope);
            } else {
                self.undecodable.push(EnvelopeKind::SiteImpact);
                if let Some(row) = self
                    .ledger
                    .iter_mut()
                    .find(|l| l.product_id == envelope.product_id)
                {
                    row.drawn = false;
                    row.decode_failed = true;
                }
            }
        }
        self.motion_envelopes
            .sort_by(|a, b| a.product_id.cmp(&b.product_id));
    }

    fn finish(mut self) -> Self {
        self.station_mmi
            .sort_by(|left, right| left.product_id.cmp(&right.product_id));
        // Arrival fields in a stable display order, so a map does not reorder
        // itself because a delta arrived in a different sequence.
        self.arrival_fields
            .sort_by(|left, right| left.product_id.cmp(&right.product_id));
        self.source_magnitudes
            .sort_by(|a, b| a.product_id.cmp(&b.product_id));
        self.source_revisions
            .sort_by(|left, right| left.product_id.cmp(&right.product_id));
        self.source_estimates
            .sort_by(|left, right| left.product_id.cmp(&right.product_id));
        self.hypotheses
            .sort_by(|left, right| left.hypothesis_id.cmp(&right.hypothesis_id));
        self.stations
            .sort_by(|left, right| left.station_id.cmp(&right.station_id));
        self.direct_nowcasts
            .sort_by(|a, b| a.product_id.cmp(&b.product_id));
        self.source_predictions
            .sort_by(|a, b| a.product_id.cmp(&b.product_id));
        self.source_intensities
            .sort_by(|a, b| a.product_id.cmp(&b.product_id));
        self.station_motion.sort_by(|left, right| {
            (
                &left.payload.station_id,
                &left.payload.component_group,
                &left.product_id,
            )
                .cmp(&(
                    &right.payload.station_id,
                    &right.payload.component_group,
                    &right.product_id,
                ))
        });
        self.motions
            .sort_by(|left, right| left.product_id.cmp(&right.product_id));
        self.detections.sort_by(|left, right| {
            (
                &left.payload.stream.network,
                &left.payload.stream.station,
                left.payload.first_crossing_utc,
                &left.product_id,
                left.revision,
            )
                .cmp(&(
                    &right.payload.stream.network,
                    &right.payload.stream.station,
                    right.payload.first_crossing_utc,
                    &right.product_id,
                    right.revision,
                ))
        });
        self.picks.sort_by(|left, right| {
            (
                left.payload.onset_utc,
                &left.payload.candidate_id,
                &left.product_id,
                left.revision,
            )
                .cmp(&(
                    right.payload.onset_utc,
                    &right.payload.candidate_id,
                    &right.product_id,
                    right.revision,
                ))
        });
        self.sites.sort_by(|left, right| {
            (
                &left.payload.site_id,
                left.payload.revision,
                &left.product_id,
            )
                .cmp(&(
                    &right.payload.site_id,
                    right.payload.revision,
                    &right.product_id,
                ))
        });
        let mut ambiguous_site_products = std::collections::BTreeSet::new();
        let mut first = 0;
        while first < self.sites.len() {
            let site_id = self.sites[first].payload.site_id.clone();
            let mut after = first + 1;
            while after < self.sites.len() && self.sites[after].payload.site_id == site_id {
                after += 1;
            }
            if after - first > 1 {
                ambiguous_site_products.extend(
                    self.sites[first..after]
                        .iter()
                        .map(|site| site.product_id.clone()),
                );
            }
            first = after;
        }
        if !ambiguous_site_products.is_empty() {
            self.undecodable.extend(std::iter::repeat_n(
                EnvelopeKind::MonitoredSiteState,
                ambiguous_site_products.len(),
            ));
            self.sites
                .retain(|site| !ambiguous_site_products.contains(&site.product_id));
            for held in &mut self.ledger {
                if ambiguous_site_products.contains(&held.product_id) {
                    held.drawn = false;
                    held.decode_failed = true;
                }
            }
        }
        self.site_impacts.sort_by(|left, right| {
            (
                &left.payload.site_id,
                left.payload.site_revision,
                &left.product_id,
            )
                .cmp(&(
                    &right.payload.site_id,
                    right.payload.site_revision,
                    &right.product_id,
                ))
        });
        // The ledger in a stable order too, so a list of what exists does not
        // reshuffle between frames.
        self.ledger.sort_by(|left, right| {
            (left.kind, &left.product_id, left.revision).cmp(&(
                right.kind,
                &right.product_id,
                right.revision,
            ))
        });

        // The grid comes from whatever product defines one. An arrival field
        // will do when no motion grid has arrived yet, so the map has an extent
        // as soon as anything geographic does.
        if self.grid.is_none() {
            self.grid = self.arrival_fields.first().map(|field| field.grid.clone());
        }
        self
    }

    #[must_use]
    pub fn lifecycle_views(&self) -> &[LifecycleProjection] {
        &self.lifecycle_views
    }

    #[must_use]
    pub fn decision_views(&self) -> &[DecisionProjection] {
        &self.decision_views
    }

    /// Products that are current: active or final.
    #[must_use]
    pub fn current(&self) -> Vec<&HeldProduct> {
        self.ledger
            .iter()
            .filter(|held| held.lifecycle.is_current())
            .collect()
    }

    pub(crate) fn current_field_origin(&self, id: &str) -> Option<(&OpaqueId, Revision)> {
        let mut origins = self.ledger.iter().filter(|row| {
            row.field_id.as_deref() == Some(id)
                && row.lifecycle.is_current()
                && row.drawn
                && !row.decode_failed
                && row.display_withheld_reason.is_none()
        });
        let origin = origins.next()?;
        origins
            .next()
            .is_none()
            .then_some((&origin.product_id, origin.revision))
    }

    /// Products the producer withdrew, with the reason it gave.
    ///
    /// Kept visible. A value that was on the screen and then was not is a
    /// different event from a value that never arrived, and only the producer
    /// can say which happened.
    #[must_use]
    pub fn withdrawn(&self) -> Vec<&HeldProduct> {
        self.ledger
            .iter()
            .filter(|held| !held.lifecycle.is_current())
            .collect()
    }

    /// Current products this console holds but does not draw.
    ///
    /// The gap between what the backend published and what is on the screen.
    /// Section 9.1's product set arrives here until a view exists for it.
    #[must_use]
    pub fn undrawn(&self) -> Vec<&HeldProduct> {
        self.ledger
            .iter()
            .filter(|held| {
                held.lifecycle.is_current()
                    && !held.drawn
                    && !held.decode_failed
                    && held.display_withheld_reason.is_none()
            })
            .collect()
    }

    /// Whether two producers published the same kind in this state.
    ///
    /// Disagreement is a thing to show, not to resolve. This console has no
    /// basis for preferring one component's answer over another's, and picking
    /// silently would hide that a choice was made at all.
    #[must_use]
    pub fn contested_kinds(&self) -> Vec<EnvelopeKind> {
        let mut seen: std::collections::BTreeMap<EnvelopeKind, std::collections::BTreeSet<&str>> =
            std::collections::BTreeMap::new();
        for held in self
            .ledger
            .iter()
            .filter(|held| held.lifecycle.is_current())
        {
            seen.entry(held.kind)
                .or_default()
                .insert(held.producer.as_str());
        }
        seen.into_iter()
            .filter_map(|(kind, producers)| (producers.len() > 1).then_some(kind))
            .collect()
    }

    /// The grid every drawn product is defined on.
    #[must_use]
    pub fn grid(&self) -> Option<&Grid> {
        self.direct_nowcasts
            .first()
            .map(|f| &f.payload.config.grid)
            .or_else(|| {
                self.source_predictions
                    .first()
                    .map(|f| &f.payload.config.grid)
            })
            .or(self.grid.as_ref())
    }

    /// The fault discretization, when a source has published one.
    #[must_use]
    pub fn patches(&self) -> &[FaultPatch] {
        &self.patches
    }

    /// Station observations, in station order.
    #[must_use]
    pub fn stations(&self) -> &[StationObservation] {
        &self.stations
    }
    #[must_use]
    pub fn station_motion(&self) -> &[StationProduct<StationMotionObservation>] {
        &self.station_motion
    }

    pub(crate) fn station_motion_provenance(
        &self,
        motion: &StationProduct<StationMotionObservation>,
    ) -> Option<&StationMotionProvenance> {
        self.station_motion_provenance
            .get(&motion.product_id)
            .filter(|provenance| provenance.revision == motion.revision)
    }

    pub(crate) fn site_arrival_count(&self) -> usize {
        self.site_arrivals.len()
    }

    #[must_use]
    pub fn station_mmi(&self) -> &[StationProduct<StationMmiObservation>] {
        &self.station_mmi
    }

    #[must_use]
    pub fn post_event_reviews(
        &self,
    ) -> &[StationProduct<eew_products::post_event::StationMotionReview>] {
        &self.post_event_reviews
    }

    /// Station detections and picks the map holds no geometry for.
    ///
    /// A detection names its station by FDSN network and station code. A map
    /// mark needs a location, and the only located product this console
    /// receives is a ground-motion station observation, whose `station_id` is
    /// the publisher's own site name rather than an FDSN identity. So the two
    /// are joined by identity and not by proximity, position in a list, or any
    /// other thing that happens to line up: a mark drawn at the wrong station
    /// is worse than no mark, because nothing on screen would contradict it.
    ///
    /// Returns `(detections, picks)` that cannot be placed. Both zero means
    /// either that everything is placeable or that there is nothing to place,
    /// and the caller distinguishes those by asking how many exist.
    #[must_use]
    pub fn unplaced_station_products(&self) -> (usize, usize) {
        let located = |network: &str, station: &str| {
            let fdsn = format!("{network}.{station}");
            self.stations.iter().any(|observation| {
                observation.station_id == fdsn || observation.station_id == station
            })
        };
        let detections = self
            .detections
            .iter()
            .filter(|detection| {
                !located(
                    &detection.payload.stream.network,
                    &detection.payload.stream.station,
                )
            })
            .count();
        // A pick carries no station of its own: it names the candidate it
        // refines, and the candidate names the station. So a pick is placeable
        // exactly when its candidate is, and a pick whose candidate is not held
        // is not placeable at all rather than placed somewhere plausible.
        let picks = self
            .picks
            .iter()
            .filter(|pick| {
                self.detections
                    .iter()
                    .find(|detection| detection.payload.candidate_id == pick.payload.candidate_id)
                    .is_none_or(|detection| {
                        !located(
                            &detection.payload.stream.network,
                            &detection.payload.stream.station,
                        )
                    })
            })
            .count();
        (detections, picks)
    }

    /// Validated current station detection observations in stable order.
    #[must_use]
    pub fn detections(&self) -> &[StationProduct<DetectionCandidate>] {
        &self.detections
    }

    /// Validated current phase picks in stable order.
    #[must_use]
    pub fn picks(&self) -> &[StationProduct<PhasePick>] {
        &self.picks
    }

    /// Validated current private monitored sites in stable backend identity order.
    #[must_use]
    pub fn sites(&self) -> &[SiteProduct<MonitoredSite>] {
        &self.sites
    }

    /// One current site by its backend-owned identity.
    #[must_use]
    pub fn site(&self, site_id: &OpaqueId) -> Option<&SiteProduct<MonitoredSite>> {
        self.sites
            .iter()
            .find(|site| site.payload.site_id == *site_id)
    }

    /// Validated explicit unavailable-impact products in stable site order.
    #[must_use]
    pub fn site_impacts(&self) -> &[SiteProduct<SiteImpactUnavailable>] {
        &self.site_impacts
    }

    #[must_use]
    pub fn site_motion_for(
        &self,
        site_id: &OpaqueId,
        revision: Revision,
    ) -> Vec<&StationProduct<eew_products::site_motion::NominalSiteMotion>> {
        self.site_motion
            .iter()
            .filter(|r| {
                r.payload.site_id == site_id.as_str() && r.payload.site_revision == revision.get()
            })
            .collect()
    }

    #[must_use]
    pub fn site_arrivals_for(
        &self,
        site_id: &OpaqueId,
        revision: Revision,
        backend: &crate::client::BackendView,
    ) -> Vec<&StationProduct<eew_products::site_arrival::NominalSiteArrivals>> {
        use eew_products::site_arrival::SiteReferenceClock;
        use eew_protocol::BackendMode;

        if !backend.connection.is_current() {
            return Vec::new();
        }
        let replay_clock = backend.clock.filter(|_| {
            backend.mode == Some(BackendMode::ArchiveReplay)
                && !backend.replay_clock_stale_at(std::time::Instant::now())
        });
        self.site_arrivals
            .iter()
            .filter(|r| {
                r.payload.site_id == site_id.as_str()
                    && r.payload.site_revision == revision.get()
                    && match r.payload.clock {
                        SiteReferenceClock::Replay {
                            evaluated_replay_nanos,
                            evaluated_unix_nanos,
                        } => replay_clock.is_some_and(|clock| {
                            clock
                                .replay_position_ns
                                .is_some_and(|position| position >= evaluated_replay_nanos)
                                && clock.data_time_utc.is_some_and(|now| {
                                    now.unix_nanos() >= evaluated_unix_nanos
                                        && self
                                            .replay_site_arrival_expiry
                                            .get(&r.product_id)
                                            .is_some_and(|expiry| expiry.is_none_or(|at| now < at))
                                })
                        }),
                        SiteReferenceClock::Live { .. } => {
                            backend.mode == Some(BackendMode::LiveShadow)
                        }
                    }
            })
            .collect()
    }

    #[must_use]
    pub fn motion_envelopes_for(
        &self,
        site_id: &OpaqueId,
        revision: Revision,
    ) -> Vec<&StationProduct<eew_products::motion_envelope::NominalMotionEnvelope>> {
        self.motion_envelopes
            .iter()
            .filter(|e| {
                e.payload.site_id == site_id.as_str() && e.payload.site_revision == revision.get()
            })
            .collect()
    }

    /// Every impact statement for one site and exact registry revision.
    ///
    /// Returning a collection preserves disagreement rather than silently
    /// choosing one producer should the backend ever publish more than one.
    #[must_use]
    pub fn site_impacts_for(
        &self,
        site_id: &OpaqueId,
        revision: Revision,
    ) -> Vec<&SiteProduct<SiteImpactUnavailable>> {
        self.site_impacts
            .iter()
            .filter(|impact| {
                impact.payload.site_id == site_id.as_str()
                    && impact.payload.site_revision == revision.get()
            })
            .collect()
    }

    /// Arrival fields, in display order.
    #[must_use]
    pub fn arrival_fields(&self) -> Vec<&ArrivalField> {
        self.arrival_fields.iter().collect()
    }

    pub(crate) fn map_arrival_fields(&self) -> impl Iterator<Item = &ArrivalField> {
        let source_reference = self.map_source.as_deref().and_then(|id| {
            let mut revisions = self
                .current_source_revisions()
                .filter_map(|(source, revision)| (source == id).then_some(revision));
            let revision = revisions.next()?;
            revisions
                .all(|other| other == revision)
                .then(|| format!("{id}:{revision}"))
        });
        self.arrival_fields.iter().filter(move |field| {
            self.map_source.is_none()
                || source_reference.as_deref() == Some(field.source_revision_id.as_str())
        })
    }

    /// Ground-motion products, in product order.
    #[must_use]
    pub fn motions(&self) -> Vec<&GroundMotionGrid> {
        self.motions.iter().collect()
    }

    #[must_use]
    pub fn source_intensities(
        &self,
    ) -> &[StationProduct<eew_products::source_intensity::SourceIntensityField>] {
        &self.source_intensities
    }

    /// The dominant ground-motion product, when one has arrived.
    #[must_use]
    pub fn dominant_motion(&self) -> Option<&GroundMotionGrid> {
        self.motions.first()
    }

    pub(crate) fn map_grids(&self) -> impl Iterator<Item = &Grid> {
        self.grid
            .iter()
            .chain(self.arrival_fields.iter().map(|f| &f.grid))
            .chain(self.motions.iter().map(|f| &f.grid))
            .chain(self.direct_nowcasts.iter().map(|p| &p.payload.config.grid))
            .chain(
                self.source_predictions
                    .iter()
                    .map(|p| &p.payload.config.grid),
            )
            .chain(
                self.source_intensities
                    .iter()
                    .map(|p| &p.payload.input_prediction.config.grid),
            )
    }

    pub fn legacy_motion_for(&self, measure: eew_viz::ramp::Measure) -> Option<&GroundMotionGrid> {
        self.motions
            .iter()
            .find(|f| measure.legacy_unit_scale(&f.measure, &f.units).is_some())
    }

    /// Whether the selected direct-motion field shows shaking a person could
    /// feel and should auto-display on Map + alert: at least one grid cell at
    /// or above the Wald et al. (1999) intensity II onset (0.17 %g PGA or
    /// 0.1 cm/s PGV), AND in a multi-station network (at least two active
    /// contributing stations), corroborated by at least two distinct active
    /// stations within 150 km each measuring >= 0.05 m/s² PGA or >= 0.003 m/s
    /// PGV (~MMI III), unless an active site alert already binds this exact
    /// grid revision. This suppresses single-station cultural noise spikes and
    /// distant uncorrelated transients without adding latency to real felt
    /// regional earthquakes.
    pub(crate) fn direct_field_perceptible(&self, measure: eew_viz::ramp::Measure) -> bool {
        let (cell_floor, station_floor) = match measure {
            eew_viz::ramp::Measure::Pga => (PERCEPTIBLE_PGA_SI, CORROBORATION_PGA_SI),
            eew_viz::ramp::Measure::Pgv => (PERCEPTIBLE_PGV_SI, CORROBORATION_PGV_SI),
        };
        let Some(frame) = self.direct_nowcast(measure) else {
            return false;
        };
        if !frame
            .cells
            .iter()
            .any(|cell| cell.value_si.is_some_and(|value| value >= cell_floor))
        {
            return false;
        }
        // If an active site alert is bound to this exact grid revision, always
        // allow the supporting direct-motion field to display.
        if let Some(decision) = self.current_site_decision()
            && let eew_backend::site::policy::current::CurrentSiteDecisionStatus::Active {
                parent,
                ..
            } = &decision.status
            && parent.product_id.as_str() == frame.product_id
            && parent.revision.get() == frame.revision
        {
            return true;
        }
        // Collect the distinct active contributing stations already admitted by
        // `direct_motion::compute_points` (fresh, non-excluded, non-clipped).
        let mut active_indices = std::collections::BTreeSet::new();
        for cell in &frame.cells {
            active_indices.extend(cell.contributing_inputs.iter().copied());
        }
        let mut active_sites = std::collections::BTreeSet::new();
        let mut elevated: Vec<(&str, eew_products::geometry::GeoPoint)> = Vec::new();
        for index in active_indices {
            let Some(input) = frame.inputs.get(index) else {
                continue;
            };
            active_sites.insert(input.site_id.as_str());
            let peaks = match measure {
                eew_viz::ramp::Measure::Pga => input.motion.pga.peaks.as_ref(),
                eew_viz::ramp::Measure::Pgv => input.motion.pgv.peaks.as_ref(),
            };
            let Some(peaks) = peaks else {
                continue;
            };
            let horizontal = peaks.north.max(peaks.east);
            if horizontal.is_finite()
                && horizontal >= station_floor
                && let Some(location) = input.motion.location
            {
                elevated.push((input.site_id.as_str(), location));
            }
        }
        if active_sites.len() < 2 {
            return true;
        }
        for (i, (site_a, loc_a)) in elevated.iter().enumerate() {
            for (site_b, loc_b) in elevated.iter().skip(i + 1) {
                if site_a != site_b
                    && eew_products::geometry::great_circle_km(loc_a, loc_b)
                        <= CORROBORATION_RADIUS_KM
                {
                    return true;
                }
            }
        }
        false
    }

    pub(crate) fn map_prefers_direct(&self) -> bool {
        self.map_source.is_none() && !self.direct_nowcasts.is_empty()
    }

    pub(crate) fn map_prediction(
        &self,
        measure: eew_viz::ramp::Measure,
    ) -> Option<&eew_products::source_prediction::SourcePredictionField> {
        if let Some(id) = &self.map_source {
            let measure = match measure {
                eew_viz::ramp::Measure::Pga => eew_products::source_prediction::Measure::Pga,
                eew_viz::ramp::Measure::Pgv => eew_products::source_prediction::Measure::Pgv,
            };
            self.source_predictions
                .iter()
                .map(|p| &p.payload)
                .find(|p| p.source.product_id == *id && p.measure == measure)
        } else {
            self.source_prediction(measure)
        }
    }

    /// The preferred published field for this measure, in the same order as the renderer.
    pub fn map_field_info(
        &self,
        measure: eew_viz::ramp::Measure,
    ) -> Option<(ProductKind, &Grid, &str, &str)> {
        if self.map_prefers_direct() {
            self.direct_nowcast(measure).map(|f| {
                (
                    ProductKind::DirectObservedNowcast,
                    &f.config.grid,
                    f.product_id.as_str(),
                    f.qualification.as_str(),
                )
            })
        } else if let Some(f) = self.map_prediction(measure) {
            Some((
                ProductKind::SourcePrediction,
                &f.config.grid,
                f.product_id.as_str(),
                f.qualification.as_str(),
            ))
        } else if self.map_source.is_some() {
            None
        } else {
            self.legacy_motion_for(measure).map(|f| {
                (
                    f.product_kind,
                    &f.grid,
                    f.product_id.as_str(),
                    f.qualification.as_str(),
                )
            })
        }
    }

    /// Use the active field's geometry for picking and pinning. Arrival-only
    /// views still admit the grid supplied by their original product.
    pub fn inspection_grid(&self, measure: eew_viz::ramp::Measure) -> Option<&Grid> {
        self.map_field_info(measure)
            .map(|(_, grid, _, _)| grid)
            .or_else(|| self.grid())
    }

    /// Number of published numeric cells in the selected field.
    pub fn numeric_cells(&self, measure: eew_viz::ramp::Measure) -> usize {
        if self.map_prefers_direct() {
            self.direct_nowcast(measure).map_or(0, |f| {
                f.cells.iter().filter(|c| c.value_si.is_some()).count()
            })
        } else if let Some(f) = self.map_prediction(measure) {
            f.cells.iter().filter(|c| c.prediction.is_some()).count()
        } else if self.map_source.is_some() {
            0
        } else {
            self.legacy_motion_for(measure).map_or(0, |f| {
                f.quality
                    .iter()
                    .filter(|q| **q == eew_products::ground_motion::CellQuality::Ok)
                    .count()
            })
        }
    }

    /// The kind the map is painting, when there is one.
    #[must_use]
    pub fn dominant(&self) -> Option<ProductKind> {
        if self.map_prefers_direct() {
            Some(ProductKind::DirectObservedNowcast)
        } else if !self.source_predictions.is_empty() {
            Some(ProductKind::SourcePrediction)
        } else {
            self.motions.first().map(|motion| motion.product_kind)
        }
    }

    #[must_use]
    pub fn direct_nowcasts(
        &self,
    ) -> &[StationProduct<eew_products::direct_motion::DirectMotionNowcast>] {
        &self.direct_nowcasts
    }
    #[must_use]
    pub fn source_predictions(
        &self,
    ) -> &[StationProduct<eew_products::source_prediction::SourcePredictionField>] {
        &self.source_predictions
    }
    #[must_use]
    pub fn source_prediction(
        &self,
        measure: eew_viz::ramp::Measure,
    ) -> Option<&eew_products::source_prediction::SourcePredictionField> {
        let measure = match measure {
            eew_viz::ramp::Measure::Pga => eew_products::source_prediction::Measure::Pga,
            eew_viz::ramp::Measure::Pgv => eew_products::source_prediction::Measure::Pgv,
        };
        self.source_predictions
            .iter()
            .find(|f| f.payload.measure == measure)
            .map(|f| &f.payload)
    }
    #[must_use]
    pub fn direct_nowcast(
        &self,
        measure: eew_viz::ramp::Measure,
    ) -> Option<&eew_products::direct_motion::DirectMotionNowcast> {
        self.direct_nowcasts
            .iter()
            .find(|f| {
                f.payload.measure
                    == match measure {
                        eew_viz::ramp::Measure::Pga => {
                            eew_products::direct_motion::MotionMeasure::Pga
                        }
                        eew_viz::ramp::Measure::Pgv => {
                            eew_products::direct_motion::MotionMeasure::Pgv
                        }
                    }
            })
            .map(|f| &f.payload)
    }

    /// The hypocentre, when a source has published one.
    #[must_use]
    pub const fn hypocenter(&self) -> Option<&GeoPoint> {
        self.hypocenter.as_ref()
    }

    #[must_use]
    pub fn source_magnitudes(
        &self,
    ) -> &[StationProduct<eew_products::local_magnitude::SourceMagnitudeObservation>] {
        &self.source_magnitudes
    }
    #[must_use]
    pub fn source_estimates(&self) -> &[eew_products::source_v2::SourceRevisionV2] {
        &self.source_estimates
    }
    pub(crate) fn source_revisions(&self) -> &[SourceRevision] {
        &self.source_revisions
    }

    pub(crate) fn current_source_revisions(&self) -> impl Iterator<Item = (&str, u32)> {
        self.source_revisions
            .iter()
            .filter(|source| source.lifecycle.may_drive_display())
            .map(|source| (source.product_id.as_str(), source.revision))
            .chain(
                self.source_estimates
                    .iter()
                    .filter(|source| source.lifecycle.may_drive_display())
                    .map(|source| (source.product_id.as_str(), source.revision)),
            )
    }
    #[must_use]
    pub fn hypotheses(&self) -> &[eew_products::source::EventHypothesis] {
        &self.hypotheses
    }

    /// The reviewed catalogue entry, when the session supplied one.
    ///
    /// Deliberately separate from [`Self::hypocenter`]. A console that read one
    /// through the other would eventually draw an authority's answer where a
    /// system answer belongs, and the two carry entirely different weight.
    #[must_use]
    pub const fn external_reference(&self) -> Option<&SourceRevision> {
        self.external.as_ref()
    }

    /// A reviewed origin can locate a raw replay. It is never a system hypocentre.
    pub(crate) fn catalogue_map_origin(&self) -> Option<(&str, &GeoPoint)> {
        if self.grid.is_some()
            || self.dominant().is_some()
            || self.hypocenter().is_some()
            || !self.source_estimates.is_empty()
        {
            return None;
        }
        Some((
            self.external_authority()?,
            self.external_reference()?.geometry.hypocenter()?,
        ))
    }

    /// The authority that published the external reference.
    #[must_use]
    pub fn external_authority(&self) -> Option<&str> {
        match &self.external.as_ref()?.geometry {
            SourceGeometry::ExternalReviewedSource { provider, .. } => Some(provider.as_str()),
            _ => None,
        }
    }

    /// The viewport for one channel, when one has been published.
    #[must_use]
    pub fn viewport(&self, canonical_source: &str) -> Option<&WaveformViewport> {
        self.viewport_with_capture_parents(canonical_source)
            .map(|(viewport, _)| viewport)
    }

    pub(crate) fn viewport_with_capture_parents(
        &self,
        canonical_source: &str,
    ) -> Option<(&WaveformViewport, &[LineageReference])> {
        let viewport = self.viewports.get(canonical_source)?;
        Some((&viewport.payload, &viewport.capture_parents))
    }

    /// What the input link is doing, when the backend has said.
    #[must_use]
    pub const fn feed(&self) -> Option<&eew_backend::FeedHealth> {
        self.feed.as_ref()
    }

    pub(crate) fn regional_station_monitor(
        &self,
    ) -> Option<&eew_backend::live_station::monitor::Monitor> {
        self.regional_station_monitor
            .as_ref()
            .map(|monitor| &monitor.payload)
    }

    /// A vertical-only lane from the same published cut as the station roster.
    pub(crate) fn regional_vertical_motion(&self, source: &str) -> Option<&vertical_motion::Lane> {
        let monitor = self.regional_station_monitor.as_ref()?;
        let motion = self.regional_vertical_motion.as_ref()?;
        if monitor.revision != motion.revision || monitor.created_utc != motion.created_utc {
            return None;
        }
        motion
            .payload
            .lanes
            .iter()
            .find(|lane| lane.canonical_source == source)
    }

    pub(crate) fn regional_count_lane(&self, source: &str) -> Option<&count_window::Lane> {
        let monitor = self.regional_station_monitor.as_ref()?;
        let windows = self.regional_count_windows.as_ref()?;
        if monitor.revision != windows.revision || monitor.created_utc != windows.created_utc {
            return None;
        }
        windows
            .payload
            .lanes
            .iter()
            .find(|lane| lane.canonical_source == source)
    }

    pub(crate) fn regional_count_closed_prefix(
        &self,
        station: &eew_backend::live_station::monitor::Station,
        channel: &eew_backend::live_station::view::Channel,
    ) -> Option<&count_window::ClosedPrefix> {
        let monitor = self.regional_station_monitor.as_ref()?;
        let intake = self.regional_count_intake.as_ref()?;
        if monitor.revision != intake.revision
            || monitor.created_utc != intake.created_utc
            || monitor.effective_utc != intake.effective_utc
            || station.active_transport_session.as_deref()
                != Some(channel.transport_session.as_str())
            || station.health.transport_link != eew_backend::LinkState::Connected
            || self
                .regional_count_lane(&channel.canonical_source)
                .is_none()
        {
            return None;
        }
        intake
            .payload
            .prefixes
            .iter()
            .find(|prefix| prefix.matches_channel(channel))
    }

    fn bind_count_window_details(&mut self) {
        let Some(details) = &self.regional_count_details else {
            return;
        };
        let bound = self
            .regional_station_monitor
            .as_ref()
            .zip(self.regional_count_windows.as_ref())
            .is_some_and(|(monitor, windows)| {
                monitor.revision == details.revision
                    && monitor.created_utc == details.created_utc
                    && monitor.effective_utc == details.effective_utc
                    && windows.revision == details.revision
                    && windows.created_utc == details.created_utc
                    && windows.effective_utc == details.effective_utc
                    && windows.payload.lanes.len() == details.payload.lanes.len()
                    && windows
                        .payload
                        .lanes
                        .iter()
                        .zip(&details.payload.lanes)
                        .all(|(legacy, detailed)| {
                            legacy.canonical_source == detailed.canonical_source
                                && legacy.last_completed.as_ref()
                                    == detailed
                                        .last_completed
                                        .as_ref()
                                        .map(|batch| &batch.latest.observation)
                                && monitor.payload.stations.iter().any(|station| {
                                    if !station
                                        .health
                                        .configured_sources
                                        .contains(&legacy.canonical_source)
                                    {
                                        return false;
                                    }
                                    let Some(batch) = &detailed.last_completed else {
                                        return true;
                                    };
                                    station.active_transport_session.as_deref()
                                        == Some(batch.latest.observation.transport_session.as_str())
                                        && station.health.channels.iter().any(|channel| {
                                            channel.canonical_source == legacy.canonical_source
                                                && batch.matches_channel(channel)
                                        })
                                })
                        })
            });
        if !bound {
            let product_id = details.product_id.clone();
            self.regional_count_details = None;
            if let Some(held) = self
                .ledger
                .iter_mut()
                .find(|product| product.product_id == product_id)
            {
                held.drawn = false;
                held.display_withheld_reason = Some(
                    "Count window details do not match the decoded station and observation cut."
                        .to_owned(),
                );
            }
        }
    }

    pub(crate) fn regional_count_batch(
        &self,
        source: &str,
        observation: &count_window::Observation,
    ) -> Option<&count_window::CompletedBatch> {
        let batch = self
            .regional_count_details
            .as_ref()?
            .payload
            .lanes
            .iter()
            .find(|lane| lane.canonical_source == source)?
            .last_completed
            .as_ref()?;
        (batch.latest.observation == *observation).then_some(batch)
    }

    pub(crate) fn live_station_healths(
        &self,
    ) -> impl Iterator<Item = &eew_backend::live_station::view::Health> {
        let monitor = self.regional_station_monitor();
        monitor
            .into_iter()
            .flat_map(|monitor| monitor.stations.iter().map(|station| &station.health))
            .chain(
                self.development_station_health()
                    .filter(|_| monitor.is_none()),
            )
    }

    pub(crate) fn live_waveform_channels(
        &self,
    ) -> &[eew_backend::waveform::LiveWaveformSupportChannel] {
        self.live_waveform_support
            .as_ref()
            .map_or(&[], |support| support.payload.channels.as_slice())
    }

    pub(crate) fn live_waveform_channel(
        &self,
        source: &str,
    ) -> Option<&eew_backend::waveform::LiveWaveformSupportChannel> {
        let channels = self.live_waveform_channels();
        let index = channels
            .binary_search_by(|c| c.canonical_source.as_str().cmp(source))
            .ok()?;
        channels.get(index)
    }

    #[must_use]
    pub const fn development_station_health(
        &self,
    ) -> Option<&eew_backend::live_station::view::Health> {
        self.development_station_health.as_ref()
    }

    /// The open session's descriptor, as the backend published it.
    #[must_use]
    pub const fn session(&self) -> Option<&serde_json::Value> {
        self.session.as_ref()
    }

    /// The channels the open session offers, in the order it named them.
    #[must_use]
    pub fn session_channels(&self) -> Vec<String> {
        self.session
            .as_ref()
            .and_then(|session| session.get("channels"))
            .and_then(serde_json::Value::as_array)
            .map(|channels| {
                channels
                    .iter()
                    .filter_map(serde_json::Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// How many products arrived that could not be decoded.
    #[must_use]
    pub fn undecodable_count(&self) -> usize {
        self.undecodable.len()
    }
}

/// The bundled scenario, projected, for tests that need real products.
///
/// Built by running the backend's own scenario producer and projecting what it
/// publishes. That is deliberate: a test fixture assembled by hand here would
/// drift from what the backend actually sends, and the projection is exactly
/// the thing those tests are meant to exercise.
#[cfg(test)]
pub(crate) fn bundled_for_tests() -> Projected {
    bundled_at_for_tests(eew_backend::DURATION_NS)
}

/// An actual registered, acknowledged owner projected through the service.
#[cfg(test)]
pub(crate) fn lifecycle_for_tests() -> Projected {
    Projected::from_envelopes(&lifecycle_envelopes_for_tests())
}

#[cfg(test)]
fn lifecycle_envelopes_for_tests() -> Vec<ProductEnvelope> {
    use eew_backend::lifecycle::{BackendLifecycle, BackendLifecycleSettings};
    use eew_core::{EventBirth, EventLifecycleCommand, EventLifecycleProducer, ManualClock};
    use eew_domain::{
        ContentHash, DurationNanos, EvidenceClass, MonotonicTimestamp, ServerReceiptTimestamp,
    };
    use eew_protocol::{BuildIdentity, Limits, ProducerIdentity, Sha256Hex};
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let temp = tempfile::TempDir::new().expect("fixture");
        let digest = |value| ContentHash::from_bytes([value; 32]);
        let now = ProtocolTimestamp::parse("2026-08-20T00:00:00Z").expect("UTC");
        let clock = std::sync::Arc::new(ManualClock::new(
            ServerReceiptTimestamp::new(now.utc()),
            MonotonicTimestamp::from_nanos(10),
        ));
        let settings = BackendLifecycleSettings {
            evidence_class: EvidenceClass::SyntheticFaultInjection,
            producer: EventLifecycleProducer {
                software_sha256: digest(3),
                configuration_sha256: digest(4),
            },
            max_events: 8,
            max_evidence_refs: 4,
            max_lineage_refs: 4,
            max_commits: 32,
            max_storage_bytes: 1_048_576,
        };
        let mut manager = BackendLifecycle::open_or_create(
            temp.path().join("life"),
            settings,
            digest(1),
            digest(2),
            clock,
        )
        .expect("owner");
        manager
            .submit(EventLifecycleCommand::Birth(EventBirth {
                evidence_refs: vec![digest(5)],
                lease: DurationNanos::from_nanos(1000),
            }))
            .expect("birth");
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if manager.poll().expect("poll").is_some() {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            }
        })
        .await
        .expect("bounded fixture");
        let producer = ProducerIdentity {
            component: "eew-backend".to_owned(),
            build: BuildIdentity {
                build_id: OpaqueId::new("build", "test").expect("id"),
                commit_sha: "0".repeat(40),
                version: "test".to_owned(),
                target: "test".to_owned(),
                dirty: false,
            },
            configuration_sha256: Sha256Hex::from_content_hash(digest(4)),
        };
        let limits = Limits {
            maximum_message_bytes: 16_777_216,
            maximum_snapshot_products: 10_000,
            maximum_delta_changes: 1024,
            maximum_waveform_viewport_samples: 262_144,
            journal_capacity: 100_000,
            maximum_monitored_sites: 32,
        };
        let mut service =
            eew_backend::BackendService::new("service.life", "epoch.life", producer, now, limits)
                .expect("service");
        service.attach_lifecycle(manager).expect("attach");
        let mut envelopes = service.snapshot().products;
        envelopes.retain(|item| item.payload_schema_version == LIFECYCLE_VIEW_SCHEMA);
        service.close_lifecycle().await.expect("close");
        envelopes
    })
}

/// The real bundled projection plus one typed private site and unavailable impact.
#[cfg(test)]
pub(crate) fn bundled_with_site_for_tests() -> Projected {
    use eew_products::{
        CLAIM_BOUNDARY,
        site::{
            LocationUncertaintyHandling, SITE_IMPACT_UNAVAILABLE_SCHEMA, SiteImpactUnavailable,
            SiteImpactUnavailableReason,
        },
    };
    use eew_protocol::{
        LocationSource, MONITORED_SITE_STATE_SCHEMA, MonitoredSite, OpaqueId, ProtocolTimestamp,
        Revision, SitePersistencePolicy, SitePrivacyPolicy,
    };

    let mut projected = bundled_for_tests();
    let site_id = OpaqueId::new("test site", "site.local.1").expect("valid site identity");
    let site_state_id =
        OpaqueId::new("test product", "site-state/site.local.1").expect("valid product identity");
    let impact_id =
        OpaqueId::new("test product", "site-impact/site.local.1").expect("valid product identity");
    let now = ProtocolTimestamp::parse("2026-08-24T12:00:00Z").expect("valid timestamp");
    let site = MonitoredSite {
        schema_version: MONITORED_SITE_STATE_SCHEMA.to_owned(),
        site_id: site_id.clone(),
        revision: Revision::FIRST,
        label: "Private Home".to_owned(),
        latitude_degrees: 35.25,
        longitude_degrees: -117.75,
        elevation_metres: Some(810.0),
        horizontal_uncertainty_metres: 25.0,
        location_source: LocationSource::MapClick,
        location_provider: None,
        acquired_utc: now,
        persistence: SitePersistencePolicy::SessionOnly,
        privacy: SitePrivacyPolicy::PrivateLocalExact,
        active: true,
        local_decision_profile_id: None,
        created_utc: now,
        updated_utc: now,
    };
    let impact = SiteImpactUnavailable {
        schema_version: SITE_IMPACT_UNAVAILABLE_SCHEMA.to_owned(),
        product_id: impact_id.as_str().to_owned(),
        site_id: site_id.as_str().to_owned(),
        site_revision: Revision::FIRST.get(),
        reason: SiteImpactUnavailableReason::NoAuthoritativeSiteImpactProducer,
        location_uncertainty_handling:
            LocationUncertaintyHandling::NotEvaluatedBecauseImpactUnavailable,
        qualification: CLAIM_BOUNDARY.to_owned(),
    };
    projected.sites.push(SiteProduct {
        product_id: site_state_id,
        revision: Revision::FIRST,
        producer: "eew-backend".to_owned(),
        created_utc: now,
        effective_utc: now,
        payload: site,
    });
    projected.site_impacts.push(SiteProduct {
        product_id: impact_id,
        revision: Revision::FIRST,
        producer: "eew-backend".to_owned(),
        created_utc: now,
        effective_utc: now,
        payload: impact,
    });
    projected.finish()
}

/// The bundled scenario projected at one replay offset, for synchronization
/// tests that must prove products do not appear before backend publication.
#[cfg(test)]
pub(crate) fn bundled_at_for_tests(at_ns: u64) -> Projected {
    Projected::from_envelopes(&bundled_envelopes_for_tests(at_ns))
}

/// The bundled scenario's published envelopes at one replay offset.
#[cfg(test)]
pub(crate) fn bundled_envelopes_for_tests(at_ns: u64) -> Vec<eew_protocol::ProductEnvelope> {
    use eew_protocol::{BuildIdentity, Limits, OpaqueId, ProducerIdentity, Sha256Hex};

    let identity = |value: &str| OpaqueId::new("test", value).expect("a valid fixture identity");
    let producer = ProducerIdentity {
        component: "eew-backend".to_owned(),
        build: BuildIdentity {
            build_id: identity("build.test"),
            commit_sha: "0".repeat(40),
            version: "0.1.0-dev".to_owned(),
            target: "test".to_owned(),
            dirty: false,
        },
        configuration_sha256: Sha256Hex::parse(&"0".repeat(64)).expect("a valid digest"),
    };
    let limits = Limits {
        maximum_message_bytes: 16_777_216,
        maximum_snapshot_products: 10_000,
        maximum_delta_changes: 1_024,
        maximum_waveform_viewport_samples: 262_144,
        journal_capacity: 100_000,
        maximum_monitored_sites: 32,
    };
    let mut service = eew_backend::BackendService::new(
        "service.test",
        "epoch.test",
        producer,
        eew_protocol::ProtocolTimestamp::parse("2026-08-20T00:00:00Z").expect("a valid instant"),
        limits,
    )
    .expect("the bundled service opens");
    service
        .advance_to(at_ns)
        .expect("the scenario plays to the requested offset");
    service.store().products().into_iter().cloned().collect()
}

#[cfg(test)]
pub(crate) fn development_station_health_for_tests() -> eew_protocol::ProductEnvelope {
    use eew_backend::live_station::{
        DevelopmentStationProcessor,
        view::{Health, InputMode, SCHEMA},
    };
    let mut product = bundled_envelopes_for_tests(0).remove(0);
    let clock = eew_core::ClockReading {
        utc: eew_domain::ServerReceiptTimestamp::new(product.created_utc.utc()),
        monotonic: eew_domain::MonotonicTimestamp::from_nanos(10),
    };
    let health = Health {
        observed: clock,
        schema_version: SCHEMA.to_owned(),
        input_mode: InputMode::InjectedFixture,
        processing: DevelopmentStationProcessor::new(product.producer.clone())
            .expect("fixture processor")
            .summary()
            .clone(),
        motion: None,
        nowcast: None,
        source: None,
        channels: Vec::new(),
        configured_sources: vec!["FDSN:XF_DIF01_00_H_H_Z".to_owned()],
        receipt_stale_after_nanos: 5_000_000_000,
        transport_link: eew_backend::LinkState::Lost,
        known_loss_events: 2,
        retained_products: 0,
        discarded_batches: 1,
        failure_category: Some("station_output_capacity".to_owned()),
        finished: true,
        clock_quality: eew_backend::ClockQuality::HostUnqualified,
        data_age_qualified: false,
        warning_capability: false,
    };
    product.product_id =
        eew_protocol::OpaqueId::new("product_id", "development.station.health").expect("id");
    product.product_kind = eew_protocol::ProductKind::StationState;
    product.payload_schema_version = SCHEMA.to_owned();
    product.payload = serde_json::to_value(health).expect("health payload");
    product
}

/// The bundled scenario plus a reviewed catalogue entry.
///
/// The one combination the external-reference card has to get right: a real
/// authority's event on screen at the same time as this system's own station
/// products. Neither the bundled scenario nor a bare descriptor produces it,
/// so the fixture makes it explicitly.
#[cfg(test)]
pub(crate) fn bundled_with_external_reference_for_tests() -> Projected {
    use eew_products::{
        geometry::GeoPoint,
        source::{
            LifecycleState, MagnitudeEstimate, OriginTimeDistribution, SourceGeometry,
            SourceRevision,
        },
    };
    use eew_protocol::{
        BuildIdentity, Lifecycle, OpaqueId, PRODUCT_ENVELOPE_SCHEMA, ProducerIdentity,
        ProductEnvelope, ProductKind, ProtocolTimestamp, Revision, Sha256Hex,
    };

    let identity = |value: &str| OpaqueId::new("test", value).expect("a valid fixture identity");
    let now = ProtocolTimestamp::parse("2026-08-20T00:00:00Z").expect("a valid instant");
    let reference = SourceRevision {
        schema_version: SourceRevision::SCHEMA.to_owned(),
        product_id: "external.usgs.ci38457511".to_owned(),
        revision: 1,
        geometry: SourceGeometry::ExternalReviewedSource {
            hypocenter: GeoPoint::new(35.77, -117.6, 8.0).expect("a valid fixture hypocentre"),
            provider: "usgs".to_owned(),
        },
        effective_time_s: 0.0,
        generated_time_s: 0.0,
        origin_time: OriginTimeDistribution::new(0.0, 0.0, 0.0)
            .expect("a valid fixture origin time"),
        horizontal_uncertainty_km: 0.5,
        depth_uncertainty_km: 1.0,
        // A reviewed catalogue entry this system did not compute, so it carries
        // no magnitude of this system's own.
        magnitude: MagnitudeEstimate::Unavailable,
        lifecycle: LifecycleState::Final,
        evidence_class: "external_reviewed_reference".to_owned(),
        supersedes_revision: None,
        expiry_time_s: None,
        model_hashes: Vec::new(),
        input_observation_ids: Vec::new(),
    };
    let envelope = ProductEnvelope {
        schema_version: PRODUCT_ENVELOPE_SCHEMA.to_owned(),
        product_id: identity("external.usgs.ci38457511"),
        product_kind: ProductKind::SourceRevision,
        payload_schema_version: "eew.product.source-revision/1".to_owned(),
        revision: Revision::FIRST,
        lifecycle: Lifecycle::Active,
        created_utc: now,
        effective_utc: now,
        expiry_utc: None,
        producer: ProducerIdentity {
            component: "eew-backend".to_owned(),
            build: BuildIdentity {
                build_id: identity("build.test"),
                commit_sha: "0".repeat(40),
                version: "0.1.0-dev".to_owned(),
                target: "test".to_owned(),
                dirty: false,
            },
            configuration_sha256: Sha256Hex::parse(&"0".repeat(64)).expect("a valid digest"),
        },
        lineage: Vec::new(),
        status_reason: None,
        canonical_content: None,
        payload: serde_json::to_value(&reference).expect("the fixture reference serializes"),
    };

    let mut envelopes = bundled_envelopes_for_tests(eew_backend::DURATION_NS);
    envelopes.push(envelope);
    Projected::from_envelopes(&envelopes)
}

#[cfg(test)]
pub(super) use tests::motion_fixture as authored_motion_fixture;

#[cfg(test)]
mod tests {
    use super::Projected;

    #[test]
    fn archive_bulletin_fits_remote_stations_without_creating_a_grid_or_a_live_observation() {
        use eew_products::jma_bulletin::{Bulletin, Class, SCHEMA, Station};
        let data = Bulletin {
            schema_version: SCHEMA.into(),
            catalog_event_id: "event.map".into(),
            bulletin_sha256: "a".repeat(64),
            station_epochs_sha256: "b".repeat(64),
            stations: vec![
                Station {
                    code: "0000001".into(),
                    name: "South".into(),
                    latitude_deg: 24.5,
                    longitude_deg: 123.0,
                    class: Class::One,
                },
                Station {
                    code: "0000002".into(),
                    name: "North".into(),
                    latitude_deg: 45.0,
                    longitude_deg: 144.0,
                    class: Class::FiveUpper,
                },
            ],
        };
        let mut view = Projected {
            backend_mode: Some(eew_protocol::BackendMode::ArchiveReplay),
            session: Some(
                serde_json::json!({"jma_bulletin":{"event_id":"event.map","stations":2},"external_reference":{"event_id":"event.map"}}),
            ),
            bulletin: Some(crate::jma_map::Observations::new(data)),
            ..Projected::default()
        };
        let bounds = crate::scene::map_bounds(&view).unwrap().unwrap();
        assert!(bounds.south_deg() < 24.5 && bounds.north_deg() > 45.0);
        assert!(bounds.west_deg() < 123.0 && bounds.east_deg() > 144.0);
        assert!(view.inspection_grid(eew_viz::ramp::Measure::Pga).is_none());
        view.backend_mode = Some(eew_protocol::BackendMode::LiveShadow);
        assert!(view.jma_bulletin().is_none());
        assert!(crate::scene::map_bounds(&view).unwrap().is_none());
    }

    #[test]
    fn a_catalogue_only_replay_has_camera_context_without_a_shaking_field() {
        let fixture = super::bundled_with_external_reference_for_tests();
        let external = fixture.external_reference().unwrap().clone();
        let view = Projected {
            external: Some(external),
            ..Projected::default()
        };
        let (authority, point) = view.catalogue_map_origin().unwrap();
        assert_eq!(authority, "usgs");
        let bounds = crate::scene::map_bounds(&view).unwrap().unwrap();
        assert!(
            bounds.south_deg() < point.latitude_deg() && bounds.north_deg() > point.latitude_deg()
        );
        assert!(
            bounds.west_deg() < point.longitude_deg() && bounds.east_deg() > point.longitude_deg()
        );
        assert!(
            view.hypocenter().is_none()
                && view.inspection_grid(eew_viz::ramp::Measure::Pga).is_none()
        );
        assert!(fixture.catalogue_map_origin().is_none());
    }

    #[test]
    fn development_station_health_is_typed_and_refuses_false_qualification() {
        let product = super::development_station_health_for_tests();
        let projected = Projected::from_envelopes(std::slice::from_ref(&product));
        let health = projected
            .development_station_health()
            .expect("typed health");
        assert_eq!(health.known_loss_events, 2);
        assert!(health.finished);
        assert_eq!(health.processing.frames_available, 0);
        assert!(projected.stations().is_empty());
        assert!(projected.hypocenter().is_none());
        for key in ["warning_capability", "data_age_qualified"] {
            let mut invalid = product.clone();
            invalid.payload[key] = serde_json::json!(true);
            assert!(
                Projected::from_envelopes(&[invalid])
                    .development_station_health()
                    .is_none()
            );
        }
    }

    #[test]
    fn retained_waveform_support_requires_the_same_station_cut_and_scope()
    -> Result<(), Box<dyn std::error::Error>> {
        use eew_backend::{
            live_station::{monitor, view::Health},
            waveform::{
                LIVE_WAVEFORM_SUPPORT_PRODUCT_ID, LIVE_WAVEFORM_SUPPORT_SCHEMA,
                LiveWaveformSupport, LiveWaveformSupportChannel,
            },
        };

        let fixed = super::development_station_health_for_tests();
        let health: Health = serde_json::from_value(fixed.payload.clone())?;
        let source = "FDSN:XF_DIF01_00_H_H_Z";
        let mut support = fixed.clone();
        support.product_id = id(LIVE_WAVEFORM_SUPPORT_PRODUCT_ID);
        support.payload_schema_version = LIVE_WAVEFORM_SUPPORT_SCHEMA.to_owned();
        support.payload = serde_json::to_value(LiveWaveformSupport {
            schema_version: LIVE_WAVEFORM_SUPPORT_SCHEMA.to_owned(),
            channels: vec![LiveWaveformSupportChannel {
                canonical_source: source.to_owned(),
                retained_revision: 3,
                end_exclusive_utc: UtcTimestamp::from_unix_nanos(42_000_000_000)?,
            }],
        })?;
        assert!(
            Projected::from_envelopes(&[fixed.clone(), support.clone()])
                .live_waveform_channel(source)
                .is_some()
        );
        let mut old = support.clone();
        old.revision = fixed.revision.next().ok_or("fixture revision")?;
        assert!(
            Projected::from_envelopes(&[fixed.clone(), old])
                .live_waveform_channel(source)
                .is_none(),
            "an equal UTC stamp does not join different revisions"
        );

        let mut roster = fixed;
        roster.product_id = id(monitor::PRODUCT_ID);
        roster.payload_schema_version = monitor::SCHEMA.to_owned();
        roster.payload = serde_json::to_value(monitor::Monitor {
            schema_version: monitor::SCHEMA.to_owned(),
            stations: vec![monitor::Station {
                network: "XF".to_owned(),
                station: "DIF01".to_owned(),
                health,
                active_transport_session: None,
                display_ratio: None,
            }],
            ntp_clock: None,
        })?;
        support.payload["channels"][0]["canonical_source"] =
            serde_json::json!("FDSN:XF_DIF02_00_H_H_Z");
        let rejected = Projected::from_envelopes(&[roster, support]);
        assert!(rejected.regional_station_monitor().is_some());
        assert!(rejected.live_waveform_channels().is_empty());
        assert_eq!(rejected.undecodable_count(), 1);
        Ok(())
    }

    #[test]
    fn live_motion_health_keeps_legacy_reader_and_rejects_mixed_schema() {
        let mut product = super::development_station_health_for_tests();
        product.payload_schema_version = eew_backend::live_station::view::MOTION_SCHEMA.to_owned();
        product.payload["schema_version"] =
            serde_json::json!(eew_backend::live_station::view::MOTION_SCHEMA);
        product.payload["motion"] = serde_json::json!({"configuration_sha256":"3".repeat(64), "windows":12,"pga_available":12,"pgv_available":0,"expiry_products":2,"conversion_resets":3});
        assert_eq!(
            Projected::from_envelopes(std::slice::from_ref(&product))
                .development_station_health()
                .expect("motion health")
                .motion
                .as_ref()
                .expect("motion counters")
                .windows,
            12
        );
        product.payload["schema_version"] =
            serde_json::json!(eew_backend::live_station::view::SCHEMA);
        assert!(
            Projected::from_envelopes(&[product])
                .development_station_health()
                .is_none()
        );
    }
    use eew_domain::{DurationNanos, MonotonicTimestamp, UtcTimestamp};
    use eew_products::{
        CLAIM_BOUNDARY,
        detection::{
            CandidateLatency, DETECTION_CANDIDATE_SCHEMA, DETECTION_CANDIDATE_SCHEMA_V1,
            DETECTION_CANDIDATE_SCHEMA_V2, DetectionCandidate, DetectorIdentity, Eligibility,
            InputCondition, InputLineage, StreamIdentity, ThresholdBasis,
        },
        phase_pick::{
            ComponentEvidence, OnsetQuality, OnsetUncertainty, PHASE_PICK_SCHEMA,
            PHASE_PICK_SCHEMA_V1, PHASE_PICK_SCHEMA_V2, PhaseFamily, PhasePick, PickConfidence,
            PickState, PickerIdentity, Polarity, RefinerIdentity,
        },
        site::{
            LocationUncertaintyHandling, SITE_IMPACT_UNAVAILABLE_SCHEMA, SiteImpactUnavailable,
            SiteImpactUnavailableReason,
        },
        timing::{
            PickProcessingTiming, StationMonotonicBoundaries, StationProcessingTiming,
            StationUtcBoundaries,
        },
    };
    use eew_protocol::{
        BuildIdentity, Lifecycle, LocationSource, MONITORED_SITE_STATE_SCHEMA, MonitoredSite,
        OpaqueId, PRODUCT_ENVELOPE_SCHEMA, ProducerIdentity, ProductEnvelope, ProductKind,
        ProtocolTimestamp, Revision, Sha256Hex, SitePersistencePolicy, SitePrivacyPolicy,
    };

    fn development_source(product_id: &str) -> ProductEnvelope {
        let mut envelope = envelope(
            product_id,
            ProductKind::SourceRevision,
            Lifecycle::Active,
            serde_json::json!({
                "schema_version":"eew.product.source-revision/2", "product_id":product_id, "revision":1,
                "geometry":{"representation":"point_source","hypocenter":{"latitude_deg":35.0,"longitude_deg":-118.0,"depth_km":10.0}},
                "effective_time_s":4.0, "generated_time_s":4.0,
                "origin_time":{"nominal_s":0.1,"earliest_s":null,"latest_s":null},
                "horizontal_uncertainty_km":null,"depth_uncertainty_km":null,
                "magnitude":{"state":"unavailable"},"lifecycle":"growing","evidence_class":"synthetic_fault_injection",
                "supersedes_revision":null,"expiry_time_s":15.0,"model_hashes":[],"input_observation_ids":["phase.a"],
                "qualification":"authored development; fixed depth; calibrated uncertainty unknown"
            }),
        );
        envelope.payload_schema_version =
            eew_products::source_v2::SourceRevisionV2::SCHEMA.to_owned();
        envelope
    }

    #[test]
    fn plural_source_estimates_preserve_unknown_uncertainty_and_withdrawals() {
        let first = development_source("source.a");
        let second = development_source("source.b");
        let projected = Projected::from_envelopes(&[second.clone(), first.clone()]);
        assert_eq!(projected.source_estimates().len(), 2);
        assert_eq!(projected.source_estimates()[0].product_id, "source.a");
        assert!(projected.hypocenter().is_none());
        assert!(projected.external_reference().is_none());
        assert!(
            projected.source_estimates().iter().all(
                |p| p.horizontal_uncertainty_km.is_none() && p.origin_time.earliest_s.is_none()
            )
        );
        let mut withdrawn = first;
        withdrawn.lifecycle = Lifecycle::Expired;
        withdrawn.status_reason = Some("lease expired".to_owned());
        let projected = Projected::from_envelopes(&[withdrawn, second]);
        assert_eq!(projected.source_estimates().len(), 1);
        assert_eq!(projected.ledger.len(), 2);
        assert!(!projected.ledger[0].drawn);
    }

    fn live_development_source(product_id: &str) -> ProductEnvelope {
        let mut original = development_source(product_id);
        let published = original.created_utc.utc();
        let start = UtcTimestamp::from_unix_nanos(published.unix_nanos() - 4_000_000_000).unwrap();
        let timing = eew_products::source_v2::LiveSourceTiming {
            fitting_performed: true,
            session_start_utc: start,
            fitting_started_utc: published,
            fitting_started_monotonic: eew_domain::MonotonicTimestamp::from_nanos(8),
            fitting_completed_utc: published,
            fitting_completed_monotonic: eew_domain::MonotonicTimestamp::from_nanos(9),
            published_utc: published,
            published_monotonic: eew_domain::MonotonicTimestamp::from_nanos(10),
            expiry_monotonic: eew_domain::MonotonicTimestamp::from_nanos(11_000_000_010),
            clock_basis: eew_products::source_v2::LIVE_CLOCK_BASIS.to_owned(),
            data_age_qualified: false,
        };
        original.payload_schema_version =
            eew_products::source_v2::SourceRevisionV2::LIVE_SCHEMA.to_owned();
        original.payload["schema_version"] = serde_json::json!(original.payload_schema_version);
        original.payload["live_timing"] = serde_json::to_value(timing).unwrap();
        original.expiry_utc = Some(ProtocolTimestamp::from_utc(
            UtcTimestamp::from_unix_nanos(published.unix_nanos() + 11_000_000_000).unwrap(),
        ));
        original
    }

    #[test]
    fn live_source_display_lease_withholds_without_mutating_original_products() {
        let original = live_development_source("live.source");
        let published = original.created_utc.utc();
        use eew_products::site_arrival::{
            self, ArrivalReferenceState, ArrivalUnavailable, NominalSiteArrivals, OriginalParent,
            SiteReferenceClock, SourceArrivalReference,
        };
        use sha2::Digest;
        let point = NominalSiteArrivals {
            schema_version: site_arrival::SCHEMA.to_owned(),
            product_id: "live.site.arrivals".to_owned(),
            revision: 1,
            site_id: "site.clock".to_owned(),
            site_revision: 1,
            horizontal_coordinate_uncertainty_metres: 25.0,
            location_treatment:
                eew_products::site_motion::LocationTreatment::ConditionalNominalSurfaceOnly,
            clock: SiteReferenceClock::Live {
                evaluation_utc: published,
                evaluation_monotonic: eew_domain::MonotonicTimestamp::from_nanos(10),
                published_utc: published,
                published_monotonic: eew_domain::MonotonicTimestamp::from_nanos(10),
                expiry_monotonic: Some(eew_domain::MonotonicTimestamp::from_nanos(11_000_000_010)),
                clock_basis: site_arrival::LIVE_CLOCK_BASIS.to_owned(),
                data_age_qualified: false,
            },
            state: ArrivalReferenceState::SourcesEvaluated,
            parent_count: 1,
            sources: vec![SourceArrivalReference {
                source: OriginalParent {
                    product_id: original.product_id.as_str().to_owned(),
                    revision: 1,
                    schema: original.payload_schema_version.clone(),
                    envelope_sha256: format!(
                        "{:x}",
                        sha2::Sha256::digest(serde_json::to_vec(&original).unwrap())
                    ),
                    expiry_monotonic: Some(eew_domain::MonotonicTimestamp::from_nanos(
                        11_000_000_010,
                    )),
                },
                original_arrivals: [None, None],
                source_expiry_monotonic: Some(eew_domain::MonotonicTimestamp::from_nanos(
                    11_000_000_010,
                )),
                values: None,
                unavailable: Some(ArrivalUnavailable::InputValidationRefused),
            }],
            experimental: true,
            warning_capability: false,
            qualification: site_arrival::QUALIFICATION.to_owned(),
        };
        point.validate().unwrap();
        let mut point_envelope = envelope(
            "live.site.arrivals",
            ProductKind::SiteImpact,
            Lifecycle::Active,
            serde_json::to_value(point).unwrap(),
        );
        point_envelope.payload_schema_version = site_arrival::SCHEMA.to_owned();
        let received = std::time::Instant::now();
        let mut backend = crate::client::BackendView {
            mode: Some(eew_protocol::BackendMode::LiveShadow),
            connection: crate::client::Connection::Compatible,
            products: vec![original.clone(), point_envelope.clone()].into(),
            publication_received_at: received,
            latest_publication_monotonic: Some(eew_domain::MonotonicTimestamp::from_nanos(10)),
            ..Default::default()
        };
        assert_eq!(
            super::live::next_repaint_after(&backend, received),
            Some(std::time::Duration::from_secs(11))
        );
        assert_eq!(
            super::live::next_repaint_after(&backend, received + std::time::Duration::from_secs(5)),
            Some(std::time::Duration::from_secs(6))
        );
        assert_eq!(
            super::live::next_repaint_after(
                &backend,
                received + std::time::Duration::from_secs(11)
            ),
            None
        );
        assert_eq!(
            Projected::from_backend(&backend, received)
                .source_estimates()
                .len(),
            1
        );
        let site_id = OpaqueId::new("site_id", "site.clock").unwrap();
        assert_eq!(
            Projected::from_backend(&backend, received)
                .site_arrivals_for(&site_id, Revision::FIRST, &backend)
                .len(),
            1
        );
        let expired =
            Projected::from_backend(&backend, received + std::time::Duration::from_secs(11));
        assert!(expired.source_estimates().is_empty());
        assert!(
            expired
                .site_arrivals_for(&site_id, Revision::FIRST, &backend)
                .is_empty()
        );
        assert!(expired.ledger[0].display_withheld_reason.is_some());
        assert!(!expired.ledger[0].drawn);
        backend.connection = crate::client::Connection::Disconnected { since: received };
        assert_eq!(super::live::next_repaint_after(&backend, received), None);
        assert!(
            Projected::from_backend(&backend, received)
                .source_estimates()
                .is_empty()
        );
        assert!(
            Projected::from_backend(&backend, received)
                .site_arrivals_for(&site_id, Revision::FIRST, &backend)
                .is_empty()
        );
        backend.connection = crate::client::Connection::Compatible;
        backend.latest_publication_monotonic = None;
        assert_eq!(super::live::next_repaint_after(&backend, received), None);
        assert!(
            Projected::from_backend(&backend, received)
                .source_estimates()
                .is_empty()
        );
        assert!(
            Projected::from_backend(&backend, received)
                .site_arrivals_for(&site_id, Revision::FIRST, &backend)
                .is_empty()
        );
        backend.latest_publication_monotonic = Some(eew_domain::MonotonicTimestamp::from_nanos(10));
        std::sync::Arc::make_mut(&mut backend.products)[0].revision =
            Revision::FIRST.next().unwrap();
        assert!(
            Projected::from_backend(&backend, received)
                .site_arrivals_for(&site_id, Revision::FIRST, &backend)
                .is_empty()
        );
        std::sync::Arc::make_mut(&mut backend.products)[0] = original.clone();
        assert_eq!(
            backend.products.as_ref(),
            vec![original, point_envelope].as_slice()
        );
    }

    #[test]
    fn replay_site_arrivals_follow_original_parent_lease_on_clock_only_updates() {
        use crate::client::{BackendView, Connection};
        use eew_products::site_arrival::{
            self, ArrivalReferenceState, ArrivalUnavailable, NominalSiteArrivals, OriginalParent,
            SiteReferenceClock, SourceArrivalReference,
        };
        use eew_protocol::{BackendMode, ClockRunState, ClockState, Rate};
        use sha2::Digest;
        use std::{sync::Arc, time::Instant};

        let mut parent = development_source("archive.site.source");
        let evaluated = parent.effective_utc;
        let expiry = ProtocolTimestamp::from_utc(
            UtcTimestamp::from_unix_nanos(evaluated.unix_nanos() + 1_000_000_000).unwrap(),
        );
        parent.expiry_utc = Some(expiry);
        let reference_id = "archive.site.arrivals";
        let site = OpaqueId::new("site", "site.archive").unwrap();
        let reference = NominalSiteArrivals {
            schema_version: site_arrival::SCHEMA.to_owned(),
            product_id: reference_id.to_owned(),
            revision: 1,
            site_id: site.as_str().to_owned(),
            site_revision: 1,
            horizontal_coordinate_uncertainty_metres: 25.0,
            location_treatment:
                eew_products::site_motion::LocationTreatment::ConditionalNominalSurfaceOnly,
            clock: SiteReferenceClock::Replay {
                evaluated_replay_nanos: 10_000_000_000,
                evaluated_unix_nanos: evaluated.unix_nanos(),
            },
            state: ArrivalReferenceState::SourcesEvaluated,
            parent_count: 1,
            sources: vec![SourceArrivalReference {
                source: OriginalParent {
                    product_id: parent.product_id.as_str().to_owned(),
                    revision: 1,
                    schema: parent.payload_schema_version.clone(),
                    envelope_sha256: format!(
                        "{:x}",
                        sha2::Sha256::digest(serde_json::to_vec(&parent).unwrap())
                    ),
                    expiry_monotonic: None,
                },
                original_arrivals: [None, None],
                source_expiry_monotonic: None,
                values: None,
                unavailable: Some(ArrivalUnavailable::OriginalArrivalsAbsent),
            }],
            experimental: true,
            warning_capability: false,
            qualification: site_arrival::QUALIFICATION.to_owned(),
        };
        let mut product = envelope(
            reference_id,
            ProductKind::SiteImpact,
            Lifecycle::Active,
            serde_json::to_value(reference).unwrap(),
        );
        product.payload_schema_version = site_arrival::SCHEMA.to_owned();
        let initial_clock = ClockState {
            state: ClockRunState::Paused,
            observed_at_utc: evaluated,
            data_time_utc: Some(evaluated),
            replay_position_ns: Some(10_000_000_000),
            clock_uncertainty_ns: 0,
            rate: Rate::ORIGINAL,
        };
        let now = Instant::now();
        let backend = Arc::new(BackendView {
            mode: Some(BackendMode::ArchiveReplay),
            connection: Connection::Compatible,
            clock: Some(initial_clock),
            products: vec![parent, product].into(),
            ..Default::default()
        });
        let mut cache = super::cache::ProjectionCache::default();
        let mut projected = Projected::default();
        let offered = |view: &Projected, backend: &BackendView| {
            !view
                .site_arrivals_for(&site, Revision::FIRST, backend)
                .is_empty()
        };
        assert!(cache.refresh(&backend, now, &mut projected));
        assert!(offered(&projected, &backend));
        let expired = Arc::new(BackendView {
            clock: Some(ClockState {
                data_time_utc: Some(expiry),
                replay_position_ns: Some(11_000_000_000),
                ..initial_clock
            }),
            ..backend.as_ref().clone()
        });
        assert!(!cache.refresh(&expired, now, &mut projected));
        assert!(!offered(&projected, &expired));
        assert!(Arc::ptr_eq(&backend.products, &expired.products));
        let reconnect = Arc::new(BackendView {
            connection: Connection::Resnapshotting,
            ..backend.as_ref().clone()
        });
        assert!(cache.refresh(&reconnect, now, &mut projected));
        assert!(!offered(&projected, &reconnect));
        assert!(cache.refresh(&backend, now, &mut projected));
        assert!(offered(&projected, &backend));
        let mut replaced = backend.as_ref().clone();
        Arc::make_mut(&mut replaced.products)[0].revision = Revision::FIRST.next().unwrap();
        assert!(!offered(
            &Projected::from_backend(&replaced, now),
            &replaced
        ));
    }

    #[test]
    fn source_estimate_refuses_invalid_coordinates_and_invented_partial_interval() {
        for (path, value) in [
            ("/geometry/hypocenter/latitude_deg", serde_json::json!(95.0)),
            ("/origin_time/earliest_s", serde_json::json!(0.0)),
        ] {
            let mut invalid = development_source("source.invalid");
            *invalid.payload.pointer_mut(path).expect("fixture field") = value;
            let projected = Projected::from_envelopes(&[invalid]);
            assert!(projected.source_estimates().is_empty());
            assert_eq!(projected.undecodable, vec![ProductKind::SourceRevision]);
            assert!(projected.ledger[0].decode_failed);
        }
    }

    #[test]
    fn lifecycle_projection_refuses_corrupt_or_overqualified_views_without_geography() {
        let envelopes = super::lifecycle_envelopes_for_tests();
        let valid = Projected::from_envelopes(&envelopes);
        assert_eq!(valid.lifecycle_views().len(), 1);
        assert_eq!(valid.lifecycle_views()[0].rows.len(), 1);
        assert!(valid.hypocenter().is_none());
        assert!(valid.grid().is_none());
        for (field, value) in [
            ("host_utc_qualified", serde_json::json!(true)),
            ("warning_capability", serde_json::json!(true)),
            ("scientific_source_available", serde_json::json!(true)),
            ("current_leases_evaluated", serde_json::json!(true)),
            ("scope", serde_json::json!("mode_mismatch")),
            (
                "checkpoint_sha256",
                serde_json::to_value(eew_domain::ContentHash::from_bytes([0; 32])).expect("hash"),
            ),
        ] {
            let mut corrupt = envelopes.clone();
            corrupt[0].payload[field] = value;
            let rejected = Projected::from_envelopes(&corrupt);
            assert!(rejected.lifecycle_views().is_empty(), "{field}");
            assert_eq!(rejected.undecodable.len(), 1, "{field}");
            assert!(rejected.ledger[0].decode_failed);
            assert!(rejected.hypocenter().is_none());
            assert!(rejected.grid().is_none());
        }
    }

    fn id(value: &str) -> OpaqueId {
        OpaqueId::new("test", value).expect("valid identifier")
    }

    fn envelope(
        product_id: &str,
        kind: ProductKind,
        lifecycle: Lifecycle,
        payload: serde_json::Value,
    ) -> ProductEnvelope {
        let now = ProtocolTimestamp::parse("2026-08-20T00:00:00Z").expect("valid");
        ProductEnvelope {
            schema_version: PRODUCT_ENVELOPE_SCHEMA.to_owned(),
            product_id: id(product_id),
            product_kind: kind,
            payload_schema_version: "eew.product.test/1".to_owned(),
            revision: Revision::FIRST,
            lifecycle,
            created_utc: now,
            effective_utc: now,
            expiry_utc: None,
            producer: ProducerIdentity {
                component: "test".to_owned(),
                build: BuildIdentity {
                    build_id: id("build.test"),
                    commit_sha: "0".repeat(40),
                    version: "0".to_owned(),
                    target: "test".to_owned(),
                    dirty: false,
                },
                configuration_sha256: Sha256Hex::parse(&"0".repeat(64)).expect("valid"),
            },
            lineage: Vec::new(),
            status_reason: matches!(lifecycle, Lifecycle::Cancelled | Lifecycle::Expired)
                .then(|| "withdrawn".to_owned()),
            canonical_content: None,
            payload,
        }
    }

    pub(crate) fn motion_fixture() -> ProductEnvelope {
        let mut item = envelope(
            "motion.1",
            ProductKind::StationGroundMotion,
            Lifecycle::Active,
            serde_json::Value::Null,
        );
        item.payload_schema_version =
            eew_products::ground_motion_v2::STATION_MOTION_SCHEMA.to_owned();
        let now = item.created_utc.unix_nanos();
        let native = serde_json::json!({"units":"m/s^2","peaks":{"z_up":0.0,"north":0.0,"east":0.0,"horizontal_vector":0.0,"three_component_vector":0.0},
            "unavailable_reason":null,"valid_grid_start_utc":now-20_000_000,"valid_grid_end_exclusive_utc":now,"valid_sample_count":1,
            "method":"native-canonical-absolute-and-vector-peaks/1","conversion_delay_nanos":0,"conversion_history_samples":1,
            "coefficient_bits_sha256":null,"sigma_ln":null,"uncertainty_basis":null});
        let converted = serde_json::json!({"units":"m/s","peaks":null,"unavailable_reason":"conversion_warmup",
            "valid_grid_start_utc":null,"valid_grid_end_exclusive_utc":null,"valid_sample_count":0,
            "method":"bounded-zero-dc-causal-fir-integration-50hz/1","conversion_delay_nanos":5_120_000_000_u64,"conversion_history_samples":513,
            "coefficient_bits_sha256":"1e1efaa7e8d6aecee4316fc4ec46b4605d46d600c1adc081e1ac0afecd04c484","sigma_ln":null,"uncertainty_basis":null});
        let inputs=["Z","N","E"].map(|component|serde_json::json!({"canonical_source":format!("test.{component}"),
            "metadata_snapshot_sha256":"a".repeat(64),"metadata_epoch_sha256":"b".repeat(64),"response_sha256":"c".repeat(64),"resampled_values_sha256":"d".repeat(64)}));
        item.payload = serde_json::json!({"schema_version":item.payload_schema_version,"observation_id":"motion.1","station_id":"test.station",
            "component_group":"HH","location":null,"waveform_provider":"test","waveform_endpoint":"test",
            "evidence_class":"synthetic_fault_injection","causality":"causal","session_start_utc":now,"available_at_utc":now,"input_unit":"M/S**2",
            "pga":native,"pgv":converted,"inputs":inputs,"pipeline_identity":"test","pipeline_configuration_sha256":"e".repeat(64),
            "sample_rate_hz":50,"passband_hz":[0.5,20.0],"core_signal_group_delay_nanos":0,"instrument_residual_delay_nanos":null,
            "source_clock_accuracy":"unknown","quality":"unknown","amplitude_recommendation":"downweight","clipped":null,"conversion_reset":"initial",
            "experimental":true,"warning_capability":false,"qualification":"Authored decoder fixture; no scientific qualification"});
        item
    }

    #[test]
    fn post_event_reader_and_accessibility_preserve_original_zero_without_warning_admission()
    -> Result<(), Box<dyn std::error::Error>> {
        use eew_products::ground_motion_v2::StationMotionObservation;
        use eew_products::post_event::{
            METHOD, QUALIFICATION, ReviewCounts, ReviewPeak, SCHEMA, StationMotionReview,
        };
        use sha2::{Digest, Sha256};
        let mut original = motion_fixture();
        original.payload["session_start_utc"] =
            serde_json::json!(original.created_utc.unix_nanos() - 20_000_000);
        original.payload["opaque_reader_extension"] =
            serde_json::json!({"original": [0.1, 0.2, 0.3]});
        let motion: StationMotionObservation = serde_json::from_value(original.payload.clone())?;
        let end =
            UtcTimestamp::from_unix_nanos(motion.session_start_utc.unix_nanos() + 1_000_000_000)?;
        let review = StationMotionReview {
            schema_version: SCHEMA.to_owned(),
            product_id: "post-event.test".to_owned(),
            session_id: "synthetic.test".to_owned(),
            station_id: motion.station_id.clone(),
            component_group: motion.component_group.clone(),
            session_start_utc: motion.session_start_utc,
            session_end_exclusive_utc: end,
            available_at_utc: end,
            input_manifest_sha256: "a".repeat(64),
            counts: ReviewCounts {
                windows: 1,
                pgv_unavailable: 1,
                clipping_unknown: 1,
                conversion_resets: 1,
                ..Default::default()
            },
            run_unavailable_windows: 2,
            run_refused_records: 1,
            run_not_normalized_records: 1,
            pga: Some(ReviewPeak {
                input_product_id: original.product_id.as_str().to_owned(),
                input_revision: original.revision.get(),
                input_created_utc: original.created_utc.utc(),
                input_effective_utc: original.effective_utc.utc(),
                input_payload_sha256: format!(
                    "{:x}",
                    Sha256::digest(serde_json::to_vec(&original.payload)?)
                ),
                horizontal_amplitude_si: 0.0,
                input: original.payload.clone(),
            }),
            pgv: None,
            method: METHOD.to_owned(),
            processing_status: "final_post_session_review_of_causal_windows".to_owned(),
            review_only: true,
            experimental: true,
            warning_capability: false,
            qualification: QUALIFICATION.to_owned(),
        };
        review.validate()?;
        let mut item = envelope(
            "post-event.test",
            ProductKind::StationGroundMotion,
            Lifecycle::Final,
            serde_json::to_value(review)?,
        );
        item.payload_schema_version = SCHEMA.to_owned();
        item.created_utc = ProtocolTimestamp::from_utc(end);
        item.effective_utc = item.created_utc;
        item.expiry_utc = None;
        let projected = Projected::from_envelopes(std::slice::from_ref(&item));
        assert_eq!(projected.post_event_reviews().len(), 1);
        assert!(projected.station_motion().is_empty());
        assert!(projected.station_mmi().is_empty());
        assert!(projected.stations().is_empty());
        assert!(projected.motions().is_empty());
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        crate::apply_theme(&ctx);
        ctx.enable_accesskit();
        let mut readable = String::new();
        for _ in 0..2 {
            let output = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.set_min_size(egui::vec2(1600.0, 1000.0));
                    let _selection = crate::views::stations(ui, &projected, 0.0, None, None);
                });
            });
            if let Some(tree) = output.platform_output.accesskit_update {
                readable = tree
                    .nodes
                    .iter()
                    .flat_map(|(_, node)| [node.label(), node.value()])
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .to_lowercase();
            }
        }
        assert!(readable.contains("post-session station review"));
        assert!(readable.contains("original-time decisions are not revised"));
        assert!(readable.contains("0.000000e0"));
        assert!(readable.contains("absence is not zero"));
        for (pointer, value) in [
            ("/warning_capability", serde_json::json!(true)),
            ("/review_only", serde_json::json!(false)),
            ("/processing_status", serde_json::json!("finalized_jma")),
            (
                "/pga/input_payload_sha256",
                serde_json::json!("0".repeat(64)),
            ),
            ("/pga/horizontal_amplitude_si", serde_json::json!(1.0)),
            ("/counts/pgv_unavailable", serde_json::json!(0)),
        ] {
            let mut invalid = item.clone();
            *invalid
                .payload
                .pointer_mut(pointer)
                .ok_or("fixture field")? = value;
            let view = Projected::from_envelopes(&[invalid]);
            assert!(view.post_event_reviews().is_empty(), "{pointer}");
            assert!(view.station_motion().is_empty(), "{pointer}");
            assert_eq!(view.undecodable, vec![ProductKind::StationGroundMotion]);
        }
        let mut invalid = item;
        invalid.lifecycle = Lifecycle::Active;
        assert!(
            Projected::from_envelopes(&[invalid])
                .post_event_reviews()
                .is_empty()
        );
        Ok(())
    }

    #[test]
    #[ignore = "requires retained private natural review outputs; no acquisition"]
    fn post_event_natural_reader_retains_complete_original_payloads_and_fractional_values()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory =
            std::path::PathBuf::from(std::env::var("EEW_POST_EVENT_NATURAL_DIRECTORY")?);
        let mut envelopes = Vec::new();
        for name in [
            "djj-onset-i",
            "pasc-onset-e",
            "gsc-quiet-noisy",
            "pasc-quiet-noisy",
        ] {
            let record: serde_json::Value = serde_json::from_slice(&std::fs::read(
                directory.join(format!("{name}-reference.json")),
            )?)?;
            for value in record["post_event_reviews"]
                .as_array()
                .ok_or("natural reviews")?
            {
                let envelope: ProductEnvelope = serde_json::from_value(value.clone())?;
                envelopes.push(envelope);
            }
        }
        assert_eq!(envelopes.len(), 4);
        let projected = Projected::from_envelopes(&envelopes);
        assert_eq!(projected.post_event_reviews().len(), 4);
        assert!(projected.station_motion().is_empty() && projected.motions().is_empty());
        assert!(projected.undecodable.is_empty());
        for review in projected.post_event_reviews() {
            for peak in [&review.payload.pga, &review.payload.pgv]
                .into_iter()
                .flatten()
            {
                assert!(peak.horizontal_amplitude_si > 0.0);
                assert!(peak.input.get("input_frame_summary").is_some());
            }
        }
        Ok(())
    }

    #[test]
    fn source_prediction_live_requires_the_exact_current_parent_before_rendering()
    -> Result<(), Box<dyn std::error::Error>> {
        use eew_products::{
            grid::Grid,
            source::MagnitudeEstimate,
            source_intensity,
            source_prediction::{
                self, DistanceBasis, FaultStyle, FieldConfig, ReferenceSiteScenario, Region,
            },
            source_v2::{LIVE_CLOCK_BASIS, LiveSourceTiming, SourceRevisionV2},
        };
        use eew_protocol::{BackendMode, ClockRunState, ClockState, Rate};
        use eew_viz::{layers::LayerSet, layout::Rect, raster::Command};
        use sha2::{Digest, Sha256};
        use std::{
            sync::Arc,
            time::{Duration, Instant},
        };

        let config = FieldConfig {
            model_id: source_prediction::MODEL_ID.to_owned(),
            grid: Grid::new("live-prediction", 34.5, 35.5, -118.5, -117.5, 2, 2)?,
            region: Region::WesternNorthAmericaActiveShallowCrust,
            fault_style: FaultStyle::Unspecified,
            distance_basis: DistanceBasis::PointSurfaceProjectionScenario,
            reference_site: ReferenceSiteScenario {
                vs30_mps: 760.0,
                label: "authored live reference rock".to_owned(),
            },
            selected_sa_periods_s: vec![],
        };
        let pair =
            |revision: u32,
             magnitude: &str|
             -> Result<(ProductEnvelope, ProductEnvelope), Box<dyn std::error::Error>> {
                let mut parent = development_source("live.prediction.source");
                let mut source: SourceRevisionV2 = serde_json::from_value(parent.payload)?;
                let utc = parent.created_utc.unix_nanos();
                let after_first = i64::from(revision - 1) * 1_000_000_000;
                let published = UtcTimestamp::from_unix_nanos(utc + after_first)?;
                let monotonic = u64::try_from(after_first)? + 10;
                source.schema_version = SourceRevisionV2::LIVE_SCHEMA.to_owned();
                source.revision = revision;
                source.effective_time_s = 3.0 + f64::from(revision);
                source.generated_time_s = source.effective_time_s;
                source.expiry_time_s = Some(source.generated_time_s + 11.0);
                source.supersedes_revision = revision.checked_sub(1).filter(|n| *n != 0);
                source.origin_time.nominal_s = 0.0;
                source.magnitude = MagnitudeEstimate::ProvisionalUncalibrated {
                    value: 6.0,
                    scale: magnitude.to_owned(),
                    uncertainty: None,
                };
                source.live_timing = Some(LiveSourceTiming {
                    fitting_performed: true,
                    session_start_utc: UtcTimestamp::from_unix_nanos(utc - 4_000_000_000)?,
                    fitting_started_utc: published,
                    fitting_started_monotonic: MonotonicTimestamp::from_nanos(monotonic),
                    fitting_completed_utc: published,
                    fitting_completed_monotonic: MonotonicTimestamp::from_nanos(monotonic),
                    published_utc: published,
                    published_monotonic: MonotonicTimestamp::from_nanos(monotonic),
                    expiry_monotonic: MonotonicTimestamp::from_nanos(monotonic + 11_000_000_000),
                    clock_basis: LIVE_CLOCK_BASIS.to_owned(),
                    data_age_qualified: false,
                });
                parent.revision = Revision::new(u64::from(revision))?;
                parent.payload_schema_version = source.schema_version.clone();
                parent.created_utc = ProtocolTimestamp::from_utc(published);
                parent.effective_utc = parent.created_utc;
                parent.expiry_utc = Some(ProtocolTimestamp::from_utc(
                    UtcTimestamp::from_unix_nanos(published.unix_nanos() + 11_000_000_000)?,
                ));
                parent.payload = serde_json::to_value(&source)?;
                let payload_hash =
                    format!("{:x}", Sha256::digest(serde_json::to_vec(&parent.payload)?));
                let parent_hash = format!("{:x}", Sha256::digest(serde_json::to_vec(&parent)?));
                let field = eew_source::ground_motion::predict_field(
                    &config,
                    &source,
                    &payload_hash,
                    &"b".repeat(64),
                    source_prediction::Measure::Pga,
                )?;
                let mut child = envelope(
                    &field.product_id,
                    ProductKind::GroundMotionGrid,
                    Lifecycle::Active,
                    serde_json::to_value(&field)?,
                );
                child.revision = parent.revision;
                child.payload_schema_version = source_prediction::FIELD_SCHEMA.to_owned();
                child.producer.configuration_sha256 =
                    Sha256Hex::parse(&field.configuration_sha256)?;
                child.created_utc = parent.created_utc;
                child.effective_utc = child.created_utc;
                child.expiry_utc = parent.expiry_utc;
                child.lineage = vec![
                    eew_protocol::LineageReference {
                        kind: eew_protocol::LineageKind::Product,
                        id: id(&format!("{}:{}", source.product_id, source.revision)),
                        sha256: Some(Sha256Hex::parse(&payload_hash)?),
                    },
                    eew_protocol::LineageReference {
                        kind: eew_protocol::LineageKind::Product,
                        id: parent.product_id.clone(),
                        sha256: Some(Sha256Hex::parse(&parent_hash)?),
                    },
                ];
                Ok((parent, child))
            };
        let (parent, child) = pair(1, "Mw")?;
        let (successor, next_child) = pair(2, "Mw")?;
        assert_eq!(child.product_id, next_child.product_id);

        let received = Instant::now();
        let mut backend = crate::client::BackendView {
            connection: crate::client::Connection::Compatible,
            mode: Some(eew_protocol::BackendMode::LiveShadow),
            products: vec![parent.clone(), child.clone()].into(),
            latest_publication_monotonic: Some(MonotonicTimestamp::from_nanos(2_000_000_010)),
            publication_received_at: received,
            ..Default::default()
        };
        let painted_cells = |projected: &Projected,
                             replay_time_s: f64|
         -> Result<usize, Box<dyn std::error::Error>> {
            let preview = crate::scene::build_product_preview(
                projected,
                super::ProductKind::SourcePrediction,
                Rect::new(0.0, 0.0, 120.0, 120.0),
                1.0,
                replay_time_s,
                eew_viz::ramp::Measure::Pga,
                &LayerSet::default(),
            )?;
            Ok(preview
                .commands()
                .iter()
                .filter(|c| matches!(c, Command::FieldCell { .. }))
                .count())
        };
        let mut cache = super::cache::ProjectionCache::default();
        let mut projected = Projected::from_backend(&backend, received);
        assert!(cache.refresh(&Arc::new(backend.clone()), received, &mut projected));
        assert_eq!(painted_cells(&projected, f64::NAN)?, 4);

        let field = serde_json::from_value(child.payload.clone())?;
        let field_hash = format!("{:x}", Sha256::digest(serde_json::to_vec(&child.payload)?));
        let intensity = source_intensity::SourceIntensityField::from_prediction(
            field,
            field_hash.clone(),
            child.producer.configuration_sha256.to_hex(),
            source_intensity::FieldConfig {
                component_model_id: source_intensity::COMPONENT_MODEL_ID.to_owned(),
                gmice_model_id: eew_products::intensity::WORDEN_BILINEAR_ID.to_owned(),
                region: source_intensity::Region::California,
                distance_basis: source_intensity::DistanceBasis::PointHypocentralRuptureScenario,
            },
        )?;
        let mut live_intensity = child.clone();
        live_intensity.product_id = id(&intensity.product_id);
        live_intensity.payload_schema_version = source_intensity::FIELD_SCHEMA.to_owned();
        live_intensity.payload = serde_json::to_value(&intensity)?;
        live_intensity.lineage = vec![eew_protocol::LineageReference {
            kind: eew_protocol::LineageKind::Product,
            id: id(&format!("{}:{}", child.product_id, child.revision.get())),
            sha256: Some(Sha256Hex::parse(&field_hash)?),
        }];
        live_intensity.validate()?;

        for mode in [BackendMode::ArchiveReplay, BackendMode::OfflineDemo] {
            let replay = crate::client::BackendView {
                mode: Some(mode),
                products: vec![parent.clone(), child.clone(), live_intensity.clone()].into(),
                clock: Some(ClockState {
                    state: ClockRunState::Paused,
                    observed_at_utc: parent.created_utc,
                    data_time_utc: Some(ProtocolTimestamp::from_utc(
                        UtcTimestamp::from_unix_nanos(
                            parent.created_utc.unix_nanos() + 1_000_000_000,
                        )?,
                    )),
                    replay_position_ns: Some(5_000_000_000),
                    clock_uncertainty_ns: u64::MAX,
                    rate: Rate::ORIGINAL,
                }),
                ..backend.clone()
            };
            let view = Projected::from_backend(&replay, received);
            assert!(view.source_predictions().is_empty());
            assert!(view.source_intensities().is_empty());
            assert_eq!(painted_cells(&view, 5.0)?, 0);
        }

        projected.map_source = Some(successor.product_id.as_str().to_owned());

        backend.products = vec![successor.clone(), child.clone()].into();
        assert!(cache.refresh(&Arc::new(backend.clone()), received, &mut projected));
        assert_eq!(
            projected.map_source.as_deref(),
            Some(successor.product_id.as_str())
        );
        assert!(projected.source_predictions().is_empty());
        assert!(projected.current().iter().any(|p| {
            p.product_id == child.product_id && p.display_withheld_reason.is_some() && !p.drawn
        }));
        assert_eq!(painted_cells(&projected, f64::NAN)?, 0);

        backend.products = vec![successor.clone(), next_child.clone()].into();
        assert!(cache.refresh(&Arc::new(backend.clone()), received, &mut projected));
        assert_eq!(projected.source_predictions()[0].revision.get(), 2);
        assert_eq!(painted_cells(&projected, f64::NAN)?, 4);

        let mut changed_envelope = successor.clone();
        changed_envelope.producer.build.dirty = true;
        backend.products = vec![changed_envelope, next_child.clone()].into();
        assert!(
            Projected::from_backend(&backend, received)
                .source_predictions()
                .is_empty()
        );

        backend.products = vec![next_child.clone()].into();
        assert!(
            Projected::from_backend(&backend, received)
                .source_predictions()
                .is_empty()
        );

        let mut wrong_embedded = next_child.clone();
        wrong_embedded.payload["source"]["origin_time"]["nominal_s"] = serde_json::json!(-0.0);
        assert_eq!(wrong_embedded.payload, next_child.payload);
        backend.products = vec![successor.clone(), wrong_embedded].into();
        assert!(
            Projected::from_backend(&backend, received)
                .source_predictions()
                .is_empty()
        );

        let mut early_forecast = next_child.clone();
        early_forecast.created_utc = child.created_utc;
        early_forecast.effective_utc = child.effective_utc;
        backend.products = vec![successor.clone(), early_forecast].into();
        assert!(
            Projected::from_backend(&backend, received)
                .source_predictions()
                .is_empty()
        );

        backend.products = vec![successor, next_child].into();
        backend.connection = crate::client::Connection::CatchingUp;
        assert!(
            Projected::from_backend(&backend, received)
                .source_predictions()
                .is_empty()
        );
        backend.connection = crate::client::Connection::Compatible;
        assert!(
            Projected::from_backend(&backend, received + Duration::from_secs(10))
                .source_predictions()
                .is_empty()
        );

        let (local, incompatible) = pair(2, "ML_hutton_boore1987_development")?;
        backend.products = vec![local.clone(), incompatible.clone()].into();
        projected = Projected::from_backend(&backend, received);
        assert!(
            projected.source_predictions()[0]
                .payload
                .cells
                .iter()
                .all(|cell| {
                    cell.unavailable_reason
                        == Some(source_prediction::UnavailableReason::IncompatibleMagnitude)
                })
        );
        assert_eq!(painted_cells(&projected, f64::NAN)?, 0);

        let demo = super::bundled_at_for_tests(6_000_000_000);
        let arrivals = demo
            .arrival_fields()
            .into_iter()
            .map(|arrival| {
                let mut arrival = arrival.clone();
                arrival.source_revision_id = format!("{}:{}", local.product_id, local.revision);
                let mut body = serde_json::to_value(&arrival)?;
                body["live_timing"] = local.payload["live_timing"].clone();
                let mut original = envelope(
                    &arrival.product_id,
                    ProductKind::ArrivalField,
                    Lifecycle::Active,
                    body,
                );
                original.payload_schema_version = super::ArrivalField::SCHEMA.to_owned();
                original.created_utc = local.created_utc;
                original.effective_utc = local.effective_utc;
                original.expiry_utc = local.expiry_utc;
                Ok(original)
            })
            .collect::<Result<Vec<_>, serde_json::Error>>()?;
        assert_eq!(arrivals.len(), 2);
        let event_panel = |view: &Projected| {
            crate::a11y::tree_of(|ui| {
                assert!(crate::event_view::show(ui, view, false, true).is_none());
            })
            .nodes
            .iter()
            .flat_map(|(_, node)| node.label().into_iter().chain(node.value()))
            .collect::<Vec<_>>()
            .join("\n")
        };
        let no_forecast = "No current source prediction field is attached to this revision.";
        let refusal = "Original field has 4 of 4 cells unavailable because the source magnitude is incompatible with the forecast model.";
        backend.products = [local.clone(), incompatible]
            .into_iter()
            .chain(arrivals.iter().cloned())
            .collect::<Vec<_>>()
            .into();
        let attached = event_panel(&Projected::from_backend(&backend, received));
        assert!(attached.contains(refusal), "{attached}");
        assert!(attached.contains("Inspect Source Pga"), "{attached}");
        assert!(!attached.contains(no_forecast), "{attached}");

        backend.products = std::iter::once(local)
            .chain(arrivals)
            .collect::<Vec<_>>()
            .into();
        let absent = event_panel(&Projected::from_backend(&backend, received));
        assert!(absent.contains(no_forecast), "{absent}");
        assert!(!absent.contains(refusal), "{absent}");
        assert!(!absent.contains("Inspect Source Pga"), "{absent}");
        for text in [attached, absent] {
            assert!(text.contains("Inspect Conditional P"), "{text}");
            assert!(text.contains("Inspect Conditional S"), "{text}");
        }

        backend.products = vec![parent, child].into();
        backend.latest_publication_monotonic = Some(MonotonicTimestamp::from_nanos(9));
        let early = Arc::new(backend);
        let published = received + Duration::from_nanos(1);
        let expiry = published + Duration::from_secs(11);
        assert!(cache.refresh(&early, received, &mut projected));
        assert!(projected.source_estimates().is_empty());
        assert_eq!(painted_cells(&projected, f64::NAN)?, 0);
        assert_eq!(cache.repaint_after(received), Some(Duration::from_nanos(1)));
        assert!(cache.refresh(&early, published, &mut projected));
        assert_eq!(painted_cells(&projected, f64::NAN)?, 4);
        assert_eq!(
            cache.repaint_after(published),
            Some(Duration::from_secs(11))
        );
        assert!(cache.refresh(&early, expiry, &mut projected));
        assert!(projected.source_estimates().is_empty());
        assert_eq!(painted_cells(&projected, f64::NAN)?, 0);
        Ok(())
    }

    #[test]
    fn source_prediction_reader_map_inspector_and_previews_keep_reference_basis()
    -> Result<(), Box<dyn std::error::Error>> {
        use eew_products::{
            geometry::GeoPoint,
            grid::Grid,
            source::{LifecycleState, MagnitudeEstimate, SourceGeometry},
            source_prediction::{
                self, DistanceBasis, FaultStyle, FieldConfig, ReferenceSiteScenario, Region,
            },
            source_v2::{OriginTimeEstimate, SourceRevisionV2},
        };
        use eew_viz::{
            inspect::{CellValue, Hold},
            layers::LayerSet,
            layout::Rect,
            ramp::Measure,
            raster::Command,
        };
        use sha2::Digest;
        let config = FieldConfig {
            model_id: source_prediction::MODEL_ID.to_owned(),
            grid: Grid::new("native-prediction", 34.5, 35.5, -118.5, -117.5, 2, 2)?,
            region: Region::WesternNorthAmericaActiveShallowCrust,
            fault_style: FaultStyle::Unspecified,
            distance_basis: DistanceBasis::PointSurfaceProjectionScenario,
            reference_site: ReferenceSiteScenario {
                vs30_mps: 760.0,
                label: "authored uniform reference rock scenario".to_owned(),
            },
            selected_sa_periods_s: vec![0.2, 1.0, 3.0],
        };
        let source = SourceRevisionV2 {
            live_timing: None,
            schema_version: SourceRevisionV2::SCHEMA.to_owned(),
            product_id: "event.authored.source".to_owned(),
            revision: 1,
            geometry: SourceGeometry::PointSource {
                hypocenter: GeoPoint::new(35.0, -118.0, 10.0)?,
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
            qualification: "authored Mw scenario".to_owned(),
        };
        let source_hash = format!(
            "{:x}",
            sha2::Sha256::digest(serde_json::to_vec(&serde_json::to_value(&source)?)?)
        );
        let mut fields = Vec::new();
        let mut intensity_fields = Vec::new();
        for measure in config.measures() {
            let field = eew_source::ground_motion::predict_field(
                &config,
                &source,
                &source_hash,
                &"b".repeat(64),
                measure,
            )?;
            let mut item = envelope(
                &field.product_id,
                ProductKind::GroundMotionGrid,
                Lifecycle::Active,
                serde_json::to_value(&field)?,
            );
            item.payload_schema_version = source_prediction::FIELD_SCHEMA.to_owned();
            item.producer.configuration_sha256 = Sha256Hex::parse(&"b".repeat(64))?;
            item.lineage = vec![eew_protocol::LineageReference {
                kind: eew_protocol::LineageKind::Product,
                id: id(&format!("{}:{}", source.product_id, source.revision)),
                sha256: Some(Sha256Hex::parse(&source_hash)?),
            }];
            if matches!(
                measure,
                source_prediction::Measure::Pga | source_prediction::Measure::Pgv
            ) {
                use eew_products::source_intensity;
                let hash = format!(
                    "{:x}",
                    sha2::Sha256::digest(serde_json::to_vec(&item.payload)?)
                );
                let intensity = source_intensity::SourceIntensityField::from_prediction(
                    field.clone(),
                    hash.clone(),
                    "c".repeat(64),
                    source_intensity::FieldConfig {
                        component_model_id: source_intensity::COMPONENT_MODEL_ID.to_owned(),
                        gmice_model_id: eew_products::intensity::WORDEN_BILINEAR_ID.to_owned(),
                        region: source_intensity::Region::California,
                        distance_basis:
                            source_intensity::DistanceBasis::PointHypocentralRuptureScenario,
                    },
                )?;
                let mut child = envelope(
                    &intensity.product_id,
                    ProductKind::GroundMotionGrid,
                    Lifecycle::Active,
                    serde_json::to_value(&intensity)?,
                );
                child.payload_schema_version = source_intensity::FIELD_SCHEMA.to_owned();
                child.producer.configuration_sha256 = Sha256Hex::parse(&"c".repeat(64))?;
                child.lineage = vec![eew_protocol::LineageReference {
                    kind: eew_protocol::LineageKind::Product,
                    id: id(&format!("{}:{}", field.product_id, field.revision)),
                    sha256: Some(Sha256Hex::parse(&hash)?),
                }];
                intensity_fields.push(child);
            }
            fields.push(item);
        }
        fields.extend(intensity_fields.iter().cloned());
        let projected = Projected::from_envelopes(&fields);
        assert_eq!(projected.source_predictions().len(), 5);
        // A second earthquake has its own model extent even when the first
        // remains in the snapshot. Choosing it must change every map lookup.
        let mut second = source.clone();
        second.product_id = "event.second.source".to_owned();
        second.geometry = SourceGeometry::PointSource {
            hypocenter: GeoPoint::new(38.2, -122.3, 8.0)?,
        };
        let mut raw = serde_json::to_value(&config)?;
        raw.as_object_mut()
            .ok_or("forecast request")?
            .remove("grid");
        let req = serde_json::from_value(raw)?;
        let resolved =
            eew_source::ground_motion::resolve_field_config(&req, &second, &config.grid)?;
        let second_hash = format!(
            "{:x}",
            sha2::Sha256::digest(serde_json::to_vec(&serde_json::to_value(&second)?)?)
        );
        let second_field = eew_source::ground_motion::predict_field(
            &resolved,
            &second,
            &second_hash,
            &"b".repeat(64),
            source_prediction::Measure::Pga,
        )?;
        let mut item = fields[0].clone();
        item.product_id = id(&second_field.product_id);
        item.lineage[0].id = id(&format!("{}:1", second.product_id));
        item.lineage[0].sha256 = Some(Sha256Hex::parse(&second_hash)?);
        item.payload = serde_json::to_value(&second_field)?;
        let mut both = fields.clone();
        both.push(item);
        let mut selected = Projected::from_envelopes(&both);
        selected.map_source = Some(second.product_id.clone());
        let (_, selected_grid, product, _) = selected
            .map_field_info(Measure::Pga)
            .ok_or("selected PGA")?;
        assert_eq!(product, second_field.product_id);
        assert_eq!(selected_grid, &resolved.grid);
        assert_eq!(selected.inspection_grid(Measure::Pga), Some(&resolved.grid));
        assert_eq!(
            crate::scene::map_bounds(&selected)?,
            Some(eew_viz::camera::GeographicBounds::from_grid(
                &resolved.grid
            )?)
        );
        assert!(selected.map_field_info(Measure::Pgv).is_none());

        assert_eq!(projected.source_intensities().len(), 2);
        assert!(projected.source_intensities().iter().all(|p| {
            p.payload
                .cells
                .iter()
                .all(|c| c.estimate.is_some() && c.total_sigma_mmi.is_none())
        }));
        let intensity_parent = fields
            .iter()
            .find(|field| {
                Some(field.product_id.as_str())
                    == intensity_fields[0].payload["input_prediction"]["product_id"].as_str()
            })
            .ok_or("intensity parent envelope")?;
        check_source_intensity_parent(&intensity_fields[0], intensity_parent)?;
        for (pointer, value) in [
            ("/cells/0/estimate/value", serde_json::json!(0.0)),
            ("/cells/0/total_sigma_mmi", serde_json::json!(0.66)),
            (
                "/input_prediction_payload_sha256",
                serde_json::json!("f".repeat(64)),
            ),
        ] {
            let mut bad = intensity_fields[0].clone();
            *bad.payload
                .pointer_mut(pointer)
                .ok_or("intensity pointer")? = value;
            assert!(
                Projected::from_envelopes(&[bad])
                    .source_intensities()
                    .is_empty()
            );
        }
        assert_eq!(projected.grid(), Some(&config.grid));
        assert!(projected.direct_nowcasts().is_empty());
        let viewport = Rect::new(0.0, 0.0, 640.0, 480.0);
        let camera = crate::scene::fitted_camera(&projected, viewport, 1.0)?.ok_or("camera")?;
        let projection =
            crate::scene::map_projection(&projected, Some(&camera)).ok_or("projection")?;
        let focus = crate::scene::Focus {
            point: projection.project_point(&config.grid.cell_center(0, 0)?),
            hold: Hold::Pinned,
        };
        let inspection =
            crate::scene::inspect(&projected, Some(&camera), Some(3.0), &focus, Measure::Pga)
                .ok_or("inspection")?;
        let row = inspection
            .products
            .iter()
            .find(|r| r.kind == eew_products::ground_motion::ProductKind::SourcePrediction)
            .and_then(|r| r.availability.present())
            .ok_or("row")?;
        assert!(matches!(row.value,CellValue::ReportedUnknownUncertainty{value} if value>0.0));
        assert_eq!(row.support_count, 0);
        assert!(
            inspection
                .provenance
                .iter()
                .any(|p| p.value.contains("Vs30 760"))
        );
        assert_eq!(
            inspection.qualification,
            source_prediction::FIELD_QUALIFICATION
        );
        let layers = LayerSet::default();
        let preview = crate::scene::build_product_preview(
            &projected,
            eew_products::ground_motion::ProductKind::SourcePrediction,
            viewport,
            1.0,
            3.0,
            Measure::Pga,
            &layers,
        )?;
        assert_eq!(
            preview
                .commands()
                .iter()
                .filter(|c| matches!(c, Command::FieldCell { .. }))
                .count(),
            4
        );
        let absent = crate::scene::build_product_preview(
            &projected,
            eew_products::ground_motion::ProductKind::DirectObservedNowcast,
            viewport,
            1.0,
            3.0,
            Measure::Pga,
            &layers,
        )?;
        assert!(
            absent.commands().is_empty(),
            "a direct-motion card must not paint a source prediction"
        );
        let expired = crate::scene::build_product_preview(
            &projected,
            eew_products::ground_motion::ProductKind::SourcePrediction,
            viewport,
            1.0,
            10.0,
            Measure::Pga,
            &layers,
        )?;
        assert!(expired.commands().is_empty());
        let mut hidden_layers = layers;
        hidden_layers.set(eew_viz::layers::Layer::Field, false);
        let hidden = crate::scene::build_product_preview(
            &projected,
            eew_products::ground_motion::ProductKind::SourcePrediction,
            viewport,
            1.0,
            3.0,
            Measure::Pga,
            &hidden_layers,
        )?;
        assert!(hidden.commands().is_empty());
        let original = fields[0].payload.clone();
        for (pointer, value) in [
            ("/units", serde_json::json!("g")),
            (
                "/cells/0/prediction/total_sigma_ln",
                serde_json::json!(0.566),
            ),
            ("/source_payload_sha256", serde_json::json!("f".repeat(64))),
            (
                "/cells/0/point_surface_projection_distance_km",
                serde_json::json!(0.0),
            ),
        ] {
            let mut bad = fields[0].clone();
            *bad.payload.pointer_mut(pointer).ok_or("pointer")? = value;
            assert!(
                Projected::from_envelopes(&[bad])
                    .source_predictions()
                    .is_empty(),
                "{pointer}"
            );
        }
        assert_eq!(fields[0].payload, original);
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        crate::apply_theme(&ctx);
        ctx.enable_accesskit();
        let mut text = String::new();
        for _ in 0..2 {
            let output = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.set_min_size(egui::vec2(1800.0, 8000.0));
                    crate::views::products(ui, &projected, 3.0, Measure::Pga, &layers);
                });
            });
            if let Some(tree) = output.platform_output.accesskit_update {
                text = tree
                    .nodes
                    .iter()
                    .flat_map(|(_, n)| [n.label(), n.value()])
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .to_lowercase();
            }
        }
        assert!(text.contains("total uncertainty unknown"));
        assert!(text.contains("reference scenario"));
        assert!(text.contains("not measured site response"));
        assert!(text.contains("conditional source intensity"));
        check_site_field_references(&fields)?;
        Ok(())
    }

    fn check_site_field_references(
        fields: &[ProductEnvelope],
    ) -> Result<(), Box<dyn std::error::Error>> {
        use crate::site_fields::{self, Availability};
        use eew_products::direct_motion::{
            self, DirectMotionNowcast, MotionMeasure, NowcastConfig, NowcastInput,
        };
        let mut site = crate::projection::bundled_with_site_for_tests().sites()[0]
            .payload
            .clone();
        site.latitude_degrees = 35.1;
        site.longitude_degrees = -117.9;
        let mut motion = motion_fixture();
        motion.payload["location"] =
            serde_json::json!({"latitude_deg":35.125,"longitude_deg":-118.0,"depth_km":0.0});
        let now = motion.created_utc.unix_nanos();
        let config = NowcastConfig {
            grid: eew_products::grid::Grid::new(
                "independent-native-grid",
                34.5,
                35.5,
                -118.5,
                -117.5,
                4,
                1,
            )?,
            radius_km: 100.0,
            decay_exponent: 1.2,
            extrapolation_radius_km: 100.0,
            maximum_data_age_nanos: 10_000_000_000,
        };
        let inputs = vec![NowcastInput {
            site_id: "test.station".to_owned(),
            motion: serde_json::from_value(motion.payload)?,
            revision: 1,
            payload_sha256: "f".repeat(64),
            expiry_unix_nanos: now + 10_000_000_000,
        }];
        let frame = DirectMotionNowcast {
            live_timing: None,
            schema_version: direct_motion::SCHEMA.to_owned(),
            product_id: "direct.site-reference".to_owned(),
            revision: 1,
            model_id: direct_motion::MODEL_ID.to_owned(),
            configuration_sha256: "a".repeat(64),
            cells: direct_motion::compute_cells(&config, MotionMeasure::Pga, now, &inputs, false)?,
            config,
            measure: MotionMeasure::Pga,
            session_start_unix_nanos: now,
            available_at_unix_nanos: now,
            expiry_unix_nanos: now + 10_000_000_000,
            inputs,
            include_mmi: false,
            mmi_coefficient_bits_sha256: None,
            experimental: true,
            warning_capability: false,
            qualification: direct_motion::QUALIFICATION.to_owned(),
        };
        frame.validate()?;
        let mut direct = envelope(
            &frame.product_id,
            ProductKind::GroundMotionGrid,
            Lifecycle::Active,
            serde_json::to_value(&frame)?,
        );
        direct.payload_schema_version = direct_motion::SCHEMA.to_owned();
        direct.producer.configuration_sha256 = Sha256Hex::parse(&"a".repeat(64))?;
        direct.expiry_utc = Some(ProtocolTimestamp::from_utc(UtcTimestamp::from_unix_nanos(
            frame.expiry_unix_nanos,
        )?));
        let mut all = fields.to_vec();
        all.push(direct);
        check_displayed_source_intensity(&all)?;
        check_nominal_site_reader(&all, &site)?;
        let original = all.clone();
        let projected = Projected::from_envelopes(&all);
        let rows = site_fields::inspect(&projected, &site, Some(3.0), true);
        assert_eq!(rows.len(), 8);
        assert!(rows.iter().all(|r| r.availability == Availability::Current));
        let source = rows
            .iter()
            .find(|r| r.kind == "Conditional source motion")
            .ok_or("source row")?;
        let direct = rows
            .iter()
            .find(|r| r.kind == "Direct observed-motion envelope")
            .ok_or("direct row")?;
        assert_ne!(source.grid.rows(), direct.grid.rows());
        assert_ne!(
            source.cell.as_ref().ok_or("source cell")?.centre,
            direct.cell.as_ref().ok_or("direct cell")?.centre
        );
        assert!(
            source
                .cell
                .as_ref()
                .ok_or("cell")?
                .distance_from_coordinate_km
                > 0.0
        );
        assert_eq!(direct.value, Some(0.0));
        assert_eq!(direct.cell.as_ref().ok_or("direct cell")?.row, 1);
        assert_eq!(direct.publication_age_s, Some(3.0));
        assert!((direct.sample_age_s.ok_or("sample age")? - 3.02).abs() < 1e-12);
        for row in &rows {
            let cell = row.cell.as_ref().ok_or("cell")?;
            if let Some(parent) = projected
                .source_predictions()
                .iter()
                .find(|p| p.payload.product_id == row.product_id)
            {
                assert_eq!(
                    row.value,
                    parent.payload.cells[cell.index]
                        .prediction
                        .as_ref()
                        .map(|p| p.median_si)
                );
            }
            if let Some(parent) = projected
                .source_intensities()
                .iter()
                .find(|p| p.payload.product_id == row.product_id)
            {
                assert_eq!(
                    row.value,
                    parent.payload.cells[cell.index]
                        .estimate
                        .as_ref()
                        .map(|p| p.value)
                );
            }
        }
        for (clock, current, state) in [
            (None, true, Availability::ClockUnavailable),
            (Some(f64::NAN), true, Availability::ClockUnavailable),
            (Some(3.0), false, Availability::BackendNotCurrent),
            (Some(10.0), true, Availability::Expired),
        ] {
            let rows = site_fields::inspect(&projected, &site, clock, current);
            assert!(
                rows.iter()
                    .all(|r| r.availability == state && r.value.is_none())
            );
        }
        let before = site_fields::inspect(&projected, &site, Some(1.0), true);
        assert!(
            before
                .iter()
                .filter(|r| r.kind != "Direct observed-motion envelope")
                .all(|r| r.availability == Availability::NotYetAvailable && r.value.is_none())
        );
        let stale = site_fields::inspect(&projected, &site, Some(9.99), true);
        assert!(
            stale
                .iter()
                .filter(|r| r.kind == "Direct observed-motion envelope")
                .all(|r| r.availability == Availability::StaleSamples && r.value.is_none())
        );
        site.active = false;
        assert!(
            site_fields::inspect(&projected, &site, Some(3.0), true)
                .iter()
                .all(|r| r.availability == Availability::SiteInactive && r.value.is_none())
        );
        site.active = true;
        site.latitude_degrees = 40.0;
        assert!(
            site_fields::inspect(&projected, &site, Some(3.0), true)
                .iter()
                .all(|r| r.availability == Availability::OutsideGrid && r.value.is_none())
        );
        site.latitude_degrees = 35.1;
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        crate::apply_theme(&ctx);
        ctx.enable_accesskit();
        let backend = crate::client::BackendView {
            connection: crate::client::Connection::Compatible,
            mode: Some(eew_protocol::BackendMode::ArchiveReplay),
            clock: Some(eew_protocol::ClockState {
                state: eew_protocol::ClockRunState::Paused,
                observed_at_utc: motion.created_utc,
                data_time_utc: None,
                replay_position_ns: Some(3_000_000_000),
                clock_uncertainty_ns: 0,
                rate: eew_protocol::Rate::ORIGINAL,
            }),
            ..Default::default()
        };
        let render = |view: &crate::client::BackendView| {
            let mut text = String::new();
            for _ in 0..2 {
                let output = ctx.run(egui::RawInput::default(), |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        ui.set_min_size(egui::vec2(1800.0, 12000.0));
                        crate::site_ui::field_references(ui, &projected, &site, view);
                    });
                });
                if let Some(tree) = output.platform_output.accesskit_update {
                    text = tree
                        .nodes
                        .iter()
                        .flat_map(|(_, n)| [n.label(), n.value()])
                        .flatten()
                        .collect::<Vec<_>>()
                        .join(" ")
                        .to_lowercase();
                }
            }
            text
        };
        let text = render(&backend);
        for phrase in [
            "site impact remains unavailable",
            "supported zero",
            "independent-native-grid",
            "native-prediction",
            "whole-event",
            "finite-window",
            "coordinate uncertainty",
            "total uncertainty",
        ] {
            assert!(text.contains(phrase), "{phrase}: {text}");
        }
        let stalled = crate::client::BackendView {
            clock: Some(eew_protocol::ClockState {
                state: eew_protocol::ClockRunState::Stalled,
                ..backend.clock.ok_or("clock")?
            }),
            ..backend.clone()
        };
        let text = render(&stalled);
        assert!(
            text.contains("reported replay clock stale or stalled"),
            "{text}"
        );
        assert!(!text.contains("supported zero"), "{text}");
        assert_eq!(
            all, original,
            "inspection must not rewrite backend payloads"
        );
        Ok(())
    }

    fn check_source_intensity_parent(
        child: &ProductEnvelope,
        parent: &ProductEnvelope,
    ) -> Result<(), Box<dyn std::error::Error>> {
        use eew_products::source_intensity::SourceIntensityField;
        use sha2::{Digest, Sha256};

        let original: SourceIntensityField = serde_json::from_value(child.payload.clone())?;
        let input = &original.input_prediction;
        let verify = |products: &[ProductEnvelope]| {
            Projected::from_envelopes(products)
                .source_intensities()
                .len()
        };
        assert_eq!(verify(std::slice::from_ref(child)), 1);
        for mode in [
            eew_protocol::BackendMode::ArchiveReplay,
            eew_protocol::BackendMode::OfflineDemo,
        ] {
            for (detached, expected) in [(child, (0, 1)), (parent, (1, 0))] {
                let backend = crate::client::BackendView {
                    connection: crate::client::Connection::Compatible,
                    mode: Some(mode),
                    products: vec![detached.clone()].into(),
                    ..Default::default()
                };
                let projected = Projected::from_backend(&backend, std::time::Instant::now());
                assert_eq!(
                    (
                        projected.source_predictions().len(),
                        projected.source_intensities().len()
                    ),
                    expected
                );
            }
        }

        // A self-contained MMI remains readable when its parent is omitted.
        // A documented withdrawal or replacement supersedes the old intensity.
        let mut cancelled = parent.clone();
        cancelled.lifecycle = Lifecycle::Cancelled;
        cancelled.status_reason = Some("authored cancellation".to_owned());
        cancelled.validate()?;
        let mut next_source = input.source.clone();
        next_source.revision += 1;
        next_source.supersedes_revision = Some(input.source.revision);
        let next_source_body = serde_json::to_value(&next_source)?;
        let next_source_hash = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&next_source_body)?)
        );
        let next_prediction = eew_source::ground_motion::predict_field(
            &input.config,
            &next_source,
            &next_source_hash,
            &input.configuration_sha256,
            input.measure,
        )?;
        let mut next = parent.clone();
        next.revision = Revision::new(u64::from(next_prediction.revision))?;
        next.payload = serde_json::to_value(&next_prediction)?;
        next.lineage[0].id = id(&format!(
            "{}:{}",
            next_prediction.source.product_id, next_prediction.source.revision
        ));
        next.lineage[0].sha256 = Some(Sha256Hex::parse(&next_source_hash)?);
        let next_hash = format!("{:x}", Sha256::digest(serde_json::to_vec(&next.payload)?));
        let mut next_child = child.clone();
        next_child.revision = next.revision;
        next_child.payload = serde_json::to_value(SourceIntensityField::from_prediction(
            next_prediction,
            next_hash.clone(),
            original.configuration_sha256.clone(),
            original.config.clone(),
        )?)?;
        next_child.lineage[0].id = id(&format!("{}:{}", next.product_id, next.revision.get()));
        next_child.lineage[0].sha256 = Some(Sha256Hex::parse(&next_hash)?);

        let mut source_envelope = envelope(
            &input.source.product_id,
            ProductKind::SourceRevision,
            Lifecycle::Active,
            serde_json::to_value(&input.source)?,
        );
        source_envelope.payload_schema_version =
            eew_products::source_v2::SourceRevisionV2::SCHEMA.to_owned();
        source_envelope.revision = Revision::new(u64::from(input.source.revision))?;
        assert_eq!(
            verify(&[source_envelope.clone(), parent.clone(), child.clone()]),
            1,
        );
        let mut next_source_envelope = source_envelope.clone();
        next_source_envelope.revision = next.revision;
        next_source_envelope.payload = next_source_body;
        assert_eq!(
            verify(&[next_source_envelope, next.clone(), next_child.clone()]),
            1,
        );
        assert_eq!(verify(std::slice::from_ref(&next_child)), 1);
        assert_eq!(
            verify(&[cancelled.clone(), next_child.clone()]),
            0,
            "an older cancelled physical parent cannot be treated as absent"
        );
        let mut expired_source = source_envelope.clone();
        expired_source.lifecycle = Lifecycle::Expired;
        expired_source.status_reason = Some("authored lease elapsed".to_owned());
        expired_source.validate()?;
        let retired = Projected::from_envelopes(&[expired_source, next.clone(), next_child]);
        assert!(
            retired.source_predictions().is_empty() && retired.source_intensities().is_empty(),
            "an older expired source cannot be treated as absent"
        );

        source_envelope.payload["magnitude"]["value"] = serde_json::json!(6.25);
        let mismatched_source =
            Projected::from_envelopes(&[source_envelope, parent.clone(), child.clone()]);
        assert_eq!(
            (
                verify(&[cancelled, child.clone()]),
                verify(&[next, child.clone()]),
                mismatched_source.source_predictions().len(),
                mismatched_source.source_intensities().len(),
            ),
            (0, 0, 0, 0),
            "a withdrawn or revised parent, or a same-revision source mismatch, invalidates the field"
        );
        let mut signed_zero_parent = parent.clone();
        signed_zero_parent.payload["source"]["origin_time"]["nominal_s"] = serde_json::json!(-0.0);
        assert_eq!(signed_zero_parent.payload, parent.payload);
        assert_ne!(
            format!(
                "{:x}",
                Sha256::digest(serde_json::to_vec(&signed_zero_parent.payload)?)
            ),
            original.input_prediction_payload_sha256
        );
        let signed_zero_cut = Projected::from_envelopes(&[signed_zero_parent, child.clone()]);
        assert_eq!(signed_zero_cut.source_predictions().len(), 1);
        assert!(
            signed_zero_cut.source_intensities().is_empty(),
            "equal JSON values can differ on the producer's payload hash basis"
        );

        let mut wrong_prediction = input.clone();
        let wrong_cell = wrong_prediction
            .cells
            .iter_mut()
            .find_map(|cell| cell.prediction.as_mut())
            .ok_or("a supported cell")?;
        // Keep the reported terms, native log median and SI amplitude
        // internally consistent, while changing the model's output.
        wrong_cell.path_term += 1.0;
        wrong_cell.ln_median_native += 1.0;
        wrong_cell.median_si *= 1.0_f64.exp();
        wrong_prediction.validate()?;
        let mut wrong_parent = parent.clone();
        wrong_parent.payload = serde_json::to_value(&wrong_prediction)?;
        let wrong_hash = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&wrong_parent.payload)?)
        );
        let mut wrong_child = child.clone();
        wrong_child.payload = serde_json::to_value(SourceIntensityField::from_prediction(
            wrong_prediction,
            wrong_hash.clone(),
            original.configuration_sha256.clone(),
            original.config.clone(),
        )?)?;
        wrong_child.lineage[0].sha256 = Some(Sha256Hex::parse(&wrong_hash)?);
        let displayed = (
            Projected::from_envelopes(std::slice::from_ref(&wrong_parent))
                .source_predictions()
                .len(),
            verify(std::slice::from_ref(&wrong_child)),
            verify(&[wrong_parent, wrong_child]),
        );
        assert_eq!(
            displayed,
            (0, 0, 0),
            "arithmetic and parent digests alone cannot verify modeled shaking"
        );

        let mut other_config = input.config.clone();
        other_config.reference_site.vs30_mps = 450.0;
        let other_prediction = eew_source::ground_motion::predict_field(
            &other_config,
            &input.source,
            &input.source_payload_sha256,
            &"d".repeat(64),
            input.measure,
        )?;
        let other_hash = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&serde_json::to_value(
                &other_prediction
            )?)?)
        );
        assert_ne!(other_hash, original.input_prediction_payload_sha256);
        let other_intensity = SourceIntensityField::from_prediction(
            other_prediction,
            original.input_prediction_payload_sha256,
            original.configuration_sha256,
            original.config,
        )?;
        let mut other = child.clone();
        other.payload = serde_json::to_value(other_intensity)?;
        assert_eq!(
            verify(std::slice::from_ref(&other)),
            0,
            "the claimed parent digest should identify the embedded ground-motion prediction"
        );

        other.payload["input_prediction_payload_sha256"] = serde_json::json!(&other_hash);
        other.lineage[0].sha256 = Some(Sha256Hex::parse(&other_hash)?);
        assert_eq!(verify(std::slice::from_ref(&other)), 1);
        assert_eq!(
            verify(&[parent.clone(), other]),
            0,
            "the original prediction present in the cut must match the intensity parent"
        );
        Ok(())
    }

    fn check_displayed_source_intensity(
        envelopes: &[ProductEnvelope],
    ) -> Result<(), Box<dyn std::error::Error>> {
        use eew_protocol::{BackendMode, ClockRunState, ClockState, Rate};
        use eew_viz::{layout::Rect, ramp::Measure};

        let root = tempfile::tempdir()?;
        let mut console = crate::Console::new(
            &egui::Context::default(),
            root.path().join("mmi.sock").to_string_lossy().into_owned(),
            false,
        );
        let at = ProtocolTimestamp::parse("2026-08-20T00:00:03Z")?;
        let mut clock = ClockState {
            state: ClockRunState::Paused,
            observed_at_utc: at,
            data_time_utc: Some(at),
            replay_position_ns: Some(3_000_000_000),
            clock_uncertainty_ns: 0,
            rate: Rate::ORIGINAL,
        };
        console.backend = std::sync::Arc::new(crate::client::BackendView {
            mode: Some(BackendMode::ArchiveReplay),
            connection: crate::client::Connection::Compatible,
            clock: Some(clock),
            ..Default::default()
        });
        console.projected = Projected::from_envelopes(envelopes);
        console.view = crate::View::Map;
        console.tab = crate::SideTab::Inspect;
        let inspector_text = |console: &mut crate::Console| {
            crate::a11y::tree_of(|ui| console.inspector_panel(ui))
                .nodes
                .iter()
                .flat_map(|(_, node)| node.label().into_iter().chain(node.value()))
                .collect::<Vec<_>>()
                .join(" ")
        };
        let field_key = |console: &crate::Console| {
            crate::a11y::tree_of(|ui| console.field_key(ui))
                .nodes
                .iter()
                .flat_map(|(_, node)| node.label().into_iter().chain(node.value()))
                .collect::<Vec<_>>()
                .join(" ")
        };
        assert!(console.projected.map_prefers_direct());
        assert_eq!(
            console.displayed_grid().ok_or("direct grid")?.grid_id,
            "independent-native-grid"
        );
        assert!(inspector_text(&mut console).contains("Support radius"));
        let source = console
            .projected
            .map_prediction(Measure::Pga)
            .ok_or("source prediction")?;
        console.projected.map_source = Some(source.source.product_id.clone());
        let selected_source_text = inspector_text(&mut console);
        let source_key = field_key(&console);
        assert!(
            source_key.contains("Source prediction at native cell centres"),
            "{source_key}"
        );
        assert!(!selected_source_text.contains("Support radius"));
        assert!(!selected_source_text.contains("Larger of the two horizontal"));

        console.projected.map_source = None;
        console.operator.intensity = true;
        let intensity = console.map_intensity().ok_or("current MMI")?;
        let grid = intensity.input_prediction.config.grid.clone();
        let estimate = intensity.cells[0]
            .estimate
            .as_ref()
            .ok_or("MMI cell")?
            .value;
        assert_eq!(console.displayed_grid(), Some(&grid));
        let mmi_key = field_key(&console);
        assert!(
            mmi_key.contains("Source MMI from PGA at cell centres"),
            "{mmi_key}"
        );
        assert!(matches!(
            console.surface(),
            eew_viz::legend::Surface::Intensity
        ));
        let viewport = Rect::new(0.0, 0.0, 800.0, 600.0);
        console.ensure_map_camera(viewport, 1.0);
        let transform =
            crate::scene::map_projection(&console.projected, console.map_camera.as_ref())
                .ok_or("map transform")?;
        console.choose_map_point(transform.project_point(&grid.cell_center(0, 0)?));
        let held = console.pinned.as_ref().ok_or("MMI pin")?;
        assert_eq!((&held.grid, held.row, held.column), (&grid, 0, 0));
        let shown = inspector_text(&mut console);
        assert!(
            shown.contains("Displayed source intensity") && shown.contains("Prediction parent")
        );
        assert!(shown.contains("Cell-centre MMI"), "{shown}");
        assert!(shown.contains(&format!("{estimate:.3} MMI")));

        clock.replay_position_ns = Some(10_000_000_000);
        std::sync::Arc::make_mut(&mut console.backend).clock = Some(clock);
        console.sync_pinned_to_camera();
        assert!(console.pinned.is_none() && console.displayed_grid().is_none());
        let expired = inspector_text(&mut console);
        assert!(expired.contains("No current source MMI field is displayed."));
        assert!(!expired.contains("Support radius"));
        Ok(())
    }

    fn check_nominal_site_reader(
        originals: &[ProductEnvelope],
        site: &MonitoredSite,
    ) -> Result<(), Box<dyn std::error::Error>> {
        use eew_products::{
            site_motion::{
                self, LocationTreatment, MotionTrack, NominalSiteMotion, PointResult,
                ReferenceState,
            },
            source_prediction::Measure,
        };
        use sha2::Digest;
        let now = originals[0].effective_utc;
        let expiry = ProtocolTimestamp::from_utc(UtcTimestamp::from_unix_nanos(
            now.unix_nanos() + 10_000_000_000,
        )?);
        let mut parents = originals.to_vec();
        for e in &mut parents {
            e.expiry_utc = Some(expiry);
        }
        let point = eew_products::geometry::GeoPoint::new(
            site.latitude_degrees,
            site.longitude_degrees,
            0.0,
        )?;
        let mut tracks = Vec::new();
        for e in &parents {
            let (measure, units, basis, result, config) = match e.payload_schema_version.as_str() {
                eew_products::source_prediction::FIELD_SCHEMA => {
                    let f: eew_products::source_prediction::SourcePredictionField =
                        serde_json::from_value(e.payload.clone())?;
                    (
                        f.measure,
                        f.units.clone(),
                        f.qualification.clone(),
                        PointResult::SourceMotion {
                            cell: eew_source::ground_motion::predict_point(
                                &f.config, &f.source, &point, f.measure,
                            )?,
                        },
                        f.configuration_sha256,
                    )
                }
                eew_products::source_intensity::FIELD_SCHEMA => {
                    let f: eew_products::source_intensity::SourceIntensityField =
                        serde_json::from_value(e.payload.clone())?;
                    let c = eew_source::ground_motion::predict_point(
                        &f.input_prediction.config,
                        &f.input_prediction.source,
                        &point,
                        f.input_prediction.measure,
                    )?;
                    (
                        f.input_prediction.measure,
                        "MMI".to_owned(),
                        f.qualification.clone(),
                        PointResult::SourceMmi {
                            cell: eew_products::source_intensity::convert_point_cell(
                                &f.input_prediction.source,
                                f.input_prediction.measure,
                                &c,
                            )?,
                        },
                        f.configuration_sha256,
                    )
                }
                eew_products::direct_motion::SCHEMA => {
                    let f: eew_products::direct_motion::DirectMotionNowcast =
                        serde_json::from_value(e.payload.clone())?;
                    let mut cells = eew_products::direct_motion::compute_points(
                        &f.config,
                        f.measure,
                        now.unix_nanos(),
                        &f.inputs,
                        f.include_mmi,
                        &[point],
                    )?;
                    (
                        match f.measure {
                            eew_products::direct_motion::MotionMeasure::Pga => Measure::Pga,
                            eew_products::direct_motion::MotionMeasure::Pgv => Measure::Pgv,
                        },
                        f.measure.units().to_owned(),
                        f.qualification.clone(),
                        PointResult::DirectMotion {
                            cell: cells.remove(0),
                        },
                        f.configuration_sha256,
                    )
                }
                _ => continue,
            };
            tracks.push(MotionTrack {
                parent_product_id: e.product_id.as_str().to_owned(),
                parent_revision: e.revision.get(),
                parent_payload_sha256: format!(
                    "{:x}",
                    sha2::Sha256::digest(serde_json::to_vec(&e.payload)?)
                ),
                parent_schema: e.payload_schema_version.clone(),
                parent_expiry_unix_nanos: Some(expiry.unix_nanos()),
                measure,
                units,
                basis,
                parent_configuration_sha256: config,
                result,
            });
        }
        let p = NominalSiteMotion {
            schema_version: site_motion::SCHEMA.to_owned(),
            product_id: "site-motion.fixture".to_owned(),
            revision: 1,
            site_id: site.site_id.as_str().to_owned(),
            site_revision: site.revision.get(),
            horizontal_coordinate_uncertainty_metres: site.horizontal_uncertainty_metres,
            location_treatment: LocationTreatment::ConditionalNominalSurfaceOnly,
            evaluated_replay_nanos: 0,
            evaluated_unix_nanos: now.unix_nanos(),
            state: ReferenceState::TracksEvaluated,
            parent_count: tracks.len(),
            tracks,
            experimental: true,
            warning_capability: false,
            qualification: site_motion::QUALIFICATION.to_owned(),
        };
        p.validate()?;
        let mut reference = envelope(
            &p.product_id,
            ProductKind::SiteImpact,
            Lifecycle::Active,
            serde_json::to_value(&p)?,
        );
        reference.payload_schema_version = site_motion::SCHEMA.to_owned();
        reference.expiry_utc = Some(expiry);
        let mut state = envelope(
            "site-state.fixture",
            ProductKind::MonitoredSiteState,
            Lifecycle::Active,
            serde_json::to_value(site)?,
        );
        state.payload_schema_version = MONITORED_SITE_STATE_SCHEMA.to_owned();
        state.revision = site.revision;
        parents.push(state);
        parents.push(reference.clone());
        check_submitted_envelope_reader(&parents, &p, site)?;
        let projected = Projected::from_envelopes(&parents);
        assert_eq!(
            projected
                .site_motion_for(&site.site_id, site.revision)
                .len(),
            1
        );
        let mut at_cell_centre = p.clone();
        let track = at_cell_centre
            .tracks
            .iter_mut()
            .find(|t| matches!(t.result, PointResult::SourceMmi { .. }))
            .ok_or("source MMI track")?;
        let grid = projected
            .source_intensities()
            .iter()
            .find(|field| field.product_id.as_str() == track.parent_product_id)
            .ok_or("original MMI field")?;
        let geometry = &grid.payload.input_prediction.config.grid;
        let (row, col) = geometry
            .cell_containing(point.latitude_deg(), point.longitude_deg())
            .ok_or("containing MMI cell")?;
        let index = usize::try_from(row * geometry.columns() + col)?;
        let grid_cell = grid.payload.cells.get(index).ok_or("grid MMI")?;
        let PointResult::SourceMmi { cell: exact } = &track.result else {
            return Err("expected exact MMI".into());
        };
        assert!(
            (grid_cell.estimate.as_ref().ok_or("grid estimate")?.value
                - exact.estimate.as_ref().ok_or("exact estimate")?.value)
                .abs()
                > 0.1,
            "the test site must be off centre"
        );
        track.result = PointResult::SourceMmi {
            cell: grid_cell.clone(),
        };
        at_cell_centre.validate()?;
        let mut mismatched_location = parents.clone();
        mismatched_location.last_mut().ok_or("reference")?.payload =
            serde_json::to_value(&at_cell_centre)?;
        assert!(
            Projected::from_envelopes(&mismatched_location)
                .site_motion_for(&site.site_id, site.revision)
                .is_empty(),
            "a valid cell-centre MMI from the original field is not the saved-site MMI"
        );
        let mut wrong_source_point = p.clone();
        let track = wrong_source_point
            .tracks
            .iter_mut()
            .find(|t| matches!(t.result, PointResult::SourceMotion { .. }))
            .ok_or("source physical track")?;
        let field = projected
            .source_predictions()
            .iter()
            .find(|f| f.product_id.as_str() == track.parent_product_id)
            .ok_or("original source field")?;
        let PointResult::SourceMotion { cell: exact } = &track.result else {
            return Err("expected exact source motion".into());
        };
        let grid_cell = field.payload.cells.get(index).ok_or("grid motion")?;
        assert_ne!(grid_cell, exact, "the test site must be off centre");
        track.result = PointResult::SourceMotion {
            cell: grid_cell.clone(),
        };

        let mut wrong_direct_mmi = p.clone();
        let direct_cell = wrong_direct_mmi
            .tracks
            .iter_mut()
            .find_map(|t| match &mut t.result {
                PointResult::DirectMotion { cell } => Some(cell),
                _ => None,
            })
            .ok_or("direct motion track")?;
        assert_eq!(direct_cell.value_si, Some(0.0));
        direct_cell.value_si = Some(0.25);
        direct_cell.mmi = Some(eew_products::intensity::mmi_from_pga(25.0)?);

        let admits = |body: &NominalSiteMotion| -> Result<bool, Box<dyn std::error::Error>> {
            body.validate()?;
            let mut wrong_cut = parents.clone();
            wrong_cut.last_mut().ok_or("reference")?.payload = serde_json::to_value(body)?;
            Ok(!Projected::from_envelopes(&wrong_cut)
                .site_motion_for(&site.site_id, site.revision)
                .is_empty())
        };
        assert_eq!(
            (admits(&wrong_source_point)?, admits(&wrong_direct_mmi)?),
            (false, false),
            "point motion and direct MMI must agree with the original operator at the saved site"
        );
        for (pointer, value) in [
            ("/site_revision", serde_json::json!(99)),
            (
                "/tracks/0/parent_payload_sha256",
                serde_json::json!("f".repeat(64)),
            ),
            (
                "/tracks/0/parent_configuration_sha256",
                serde_json::json!("f".repeat(64)),
            ),
            ("/tracks/0/units", serde_json::json!("g")),
            ("/warning_capability", serde_json::json!(true)),
        ] {
            let mut bad = parents.clone();
            *bad.last_mut()
                .ok_or("reference")?
                .payload
                .pointer_mut(pointer)
                .ok_or("pointer")? = value;
            assert!(
                Projected::from_envelopes(&bad)
                    .site_motion_for(&site.site_id, site.revision)
                    .is_empty(),
                "{pointer}"
            );
        }
        let mut withdrawn = parents.clone();
        withdrawn[0].lifecycle = Lifecycle::Cancelled;
        assert!(
            Projected::from_envelopes(&withdrawn)
                .site_motion_for(&site.site_id, site.revision)
                .is_empty()
        );
        let mut extended = parents.clone();
        let mut added = parents[0].clone();
        added.product_id = id("new.current.source.child");
        added.payload["product_id"] = serde_json::json!(added.product_id.as_str());
        extended.push(added);
        assert!(
            Projected::from_envelopes(&extended)
                .site_motion_for(&site.site_id, site.revision)
                .is_empty(),
            "a changed current input set requires a new backend reference"
        );
        let backend = crate::client::BackendView {
            connection: crate::client::Connection::Compatible,
            mode: Some(eew_protocol::BackendMode::ArchiveReplay),
            clock: Some(eew_protocol::ClockState {
                state: eew_protocol::ClockRunState::Paused,
                observed_at_utc: now,
                data_time_utc: Some(now),
                replay_position_ns: Some(0),
                clock_uncertainty_ns: 0,
                rate: eew_protocol::Rate::ORIGINAL,
            }),
            ..Default::default()
        };
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        ctx.enable_accesskit();
        let render_text = |view: &crate::client::BackendView| {
            let mut text = String::new();
            let mut unavailable_count = 0;
            for _ in 0..2 {
                let output = ctx.run(egui::RawInput::default(), |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        ui.set_min_size(egui::vec2(1800.0, 12000.0));
                        crate::site_ui::nominal_site_motion(ui, &projected, site, view);
                    });
                });
                if let Some(tree) = output.platform_output.accesskit_update {
                    let labels = tree
                        .nodes
                        .iter()
                        .flat_map(|(_, n)| [n.label(), n.value()])
                        .flatten()
                        .collect::<Vec<_>>();
                    unavailable_count = tree
                        .nodes
                        .iter()
                        .filter(|(_, node)| {
                            node.value() == Some("unavailable") && node.children().is_empty()
                        })
                        .count();
                    text = labels.join(" ").to_lowercase();
                }
            }
            (text, unavailable_count)
        };
        let (text, available_view_missing_values) = render_text(&backend);
        assert_eq!(available_view_missing_values, 0);
        for phrase in [
            "backend point value",
            "conditional source motion",
            "conditional source mmi",
            "direct observed-motion envelope",
            "total uncertainty",
            "unknown",
            "parent payload sha-256",
        ] {
            assert!(text.contains(phrase), "{phrase}: {text}");
        }
        for (view, reason) in [
            (
                crate::client::BackendView {
                    clock: Some(eew_protocol::ClockState {
                        state: eew_protocol::ClockRunState::Stalled,
                        ..backend.clock.ok_or("clock")?
                    }),
                    ..backend.clone()
                },
                "reported replay clock stale or stalled",
            ),
            (
                crate::client::BackendView {
                    clock: None,
                    ..backend.clone()
                },
                "reported replay clock unavailable",
            ),
            (
                crate::client::BackendView {
                    connection: crate::client::Connection::Connecting,
                    ..backend.clone()
                },
                "backend snapshot not current",
            ),
            (
                crate::client::BackendView {
                    clock: Some(eew_protocol::ClockState {
                        data_time_utc: Some(expiry),
                        ..backend.clock.ok_or("clock")?
                    }),
                    ..backend.clone()
                },
                "reference product lease expired",
            ),
        ] {
            let (text, unavailable_count) = render_text(&view);
            assert!(text.contains(reason), "{reason}: {text}");
            assert_eq!(unavailable_count, p.tracks.len(), "{text}");
        }
        Ok(())
    }

    fn check_submitted_envelope_reader(
        parents: &[ProductEnvelope],
        reference: &eew_products::site_motion::NominalSiteMotion,
        site: &MonitoredSite,
    ) -> Result<(), Box<dyn std::error::Error>> {
        use eew_products::{
            motion_envelope::{
                self, EnvelopePair, EnvelopeState, NominalMotionEnvelope, SourceUse,
            },
            site_motion::PointResult,
        };
        use sha2::{Digest, Sha256};
        let config = motion_envelope::EnvelopeConfig {
            policy_id: motion_envelope::POLICY_ID.to_owned(),
            conversion: eew_products::source_intensity::FieldConfig {
                component_model_id: eew_products::source_intensity::COMPONENT_MODEL_ID.to_owned(),
                gmice_model_id: eew_products::intensity::WORDEN_BILINEAR_ID.to_owned(),
                region: eew_products::source_intensity::Region::California,
                distance_basis:
                    eew_products::source_intensity::DistanceBasis::PointHypocentralRuptureScenario,
            },
            include_mmi: true,
            maximum_pairs: 128,
        };
        let mut hash = Sha256::new();
        hash.update(b"eew-nominal-motion-envelope-config/1\0");
        hash.update(eew_products::source_intensity::COMPONENT_COEFFICIENT_BITS_SHA256.as_bytes());
        hash.update(eew_products::intensity::WORDEN_BILINEAR_COEFFICIENT_BITS_SHA256.as_bytes());
        hash.update(serde_json::to_vec(&config)?);
        let configuration_sha256 = format!("{:x}", hash.finalize());
        let raw = parents.last().ok_or("reference")?;
        let mut pairs = Vec::new();
        for (measure, source, direct) in motion_envelope::pair_indices(reference) {
            let conversion = if let Some(i) = source {
                let t = &reference.tracks[i];
                let original = parents
                    .iter()
                    .find(|p| p.product_id.as_str() == t.parent_product_id)
                    .ok_or("source")?;
                let f: eew_products::source_prediction::SourcePredictionField =
                    serde_json::from_value(original.payload.clone())?;
                let PointResult::SourceMotion { cell } = &t.result else {
                    return Err("source point".into());
                };
                eew_source::motion_envelope::source_larger_horizontal(t.measure, &f.source, cell)?
            } else {
                None
            };
            let direct_value = direct.and_then(|i| match &reference.tracks[i].result {
                PointResult::DirectMotion { cell } => cell.value_si,
                _ => None,
            });
            let result = eew_source::motion_envelope::maximum(
                measure,
                conversion
                    .as_ref()
                    .map(|v| v.larger_horizontal_amplitude_si),
                direct_value,
                true,
            )?;
            pairs.push(EnvelopePair {
                measure,
                source_track_index: source,
                direct_track_index: direct,
                source_use: if source.is_none() {
                    SourceUse::NotSubmitted
                } else if conversion.is_some() {
                    SourceUse::Converted
                } else {
                    SourceUse::InputUnavailable
                },
                source_component_conversion: conversion,
                direct_value_si: direct_value,
                conflicts: if source.is_some() && direct.is_some() {
                    motion_envelope::CONFLICTS.to_vec()
                } else {
                    vec![]
                },
                result,
            });
        }
        let p = NominalMotionEnvelope {
            schema_version: motion_envelope::SCHEMA.to_owned(),
            product_id: "envelope.fixture".to_owned(),
            revision: 1,
            site_id: reference.site_id.clone(),
            site_revision: reference.site_revision,
            reference_product_id: reference.product_id.clone(),
            reference_revision: reference.revision,
            reference_payload_sha256: format!(
                "{:x}",
                Sha256::digest(serde_json::to_vec(&raw.payload)?)
            ),
            reference_expiry_unix_nanos: raw.expiry_utc.map(|t| t.unix_nanos()),
            evaluated_replay_nanos: reference.evaluated_replay_nanos,
            evaluated_unix_nanos: reference.evaluated_unix_nanos,
            reference_state: reference.state,
            configuration_sha256: configuration_sha256.clone(),
            config,
            state: EnvelopeState::Evaluated,
            candidate_pair_count: pairs.len(),
            pairs,
            experimental: true,
            warning_capability: false,
            qualification: motion_envelope::QUALIFICATION.to_owned(),
        };
        p.validate()?;
        let mut child = envelope(
            &p.product_id,
            ProductKind::SiteImpact,
            Lifecycle::Active,
            serde_json::to_value(&p)?,
        );
        child.payload_schema_version = motion_envelope::SCHEMA.to_owned();
        child.expiry_utc = raw.expiry_utc;
        child.producer.configuration_sha256 = Sha256Hex::parse(&configuration_sha256)?;
        let mut inputs = parents.to_vec();
        inputs.push(child.clone());
        let projected = Projected::from_envelopes(&inputs);
        assert_eq!(
            projected
                .motion_envelopes_for(&site.site_id, site.revision)
                .len(),
            1
        );
        for (pointer, value) in [
            (
                "/reference_payload_sha256",
                serde_json::json!("f".repeat(64)),
            ),
            ("/reference_revision", serde_json::json!(99)),
            ("/site_revision", serde_json::json!(99)),
            ("/pairs/0/result/value_si", serde_json::json!(99.0)),
            ("/pairs/0/result/total_sigma_ln", serde_json::json!(0.1)),
            ("/pairs/0/source_track_index", serde_json::json!(63)),
            ("/config/include_mmi", serde_json::json!(false)),
            ("/warning_capability", serde_json::json!(true)),
        ] {
            let mut bad = inputs.clone();
            *bad.last_mut()
                .ok_or("child")?
                .payload
                .pointer_mut(pointer)
                .ok_or("pointer")? = value;
            assert!(
                Projected::from_envelopes(&bad)
                    .motion_envelopes_for(&site.site_id, site.revision)
                    .is_empty(),
                "{pointer}"
            );
        }
        let mut unbound = inputs.clone();
        unbound.remove(parents.len() - 1);
        assert!(
            Projected::from_envelopes(&unbound)
                .motion_envelopes_for(&site.site_id, site.revision)
                .is_empty()
        );
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        ctx.enable_accesskit();
        let now = raw.effective_utc;
        let backend = crate::client::BackendView {
            connection: crate::client::Connection::Compatible,
            mode: Some(eew_protocol::BackendMode::ArchiveReplay),
            clock: Some(eew_protocol::ClockState {
                state: eew_protocol::ClockRunState::Paused,
                observed_at_utc: now,
                data_time_utc: Some(now),
                replay_position_ns: Some(0),
                clock_uncertainty_ns: 0,
                rate: eew_protocol::Rate::ORIGINAL,
            }),
            ..Default::default()
        };
        let render = |view: &crate::client::BackendView| {
            let mut text = String::new();
            let mut unavailable = 0;
            for _ in 0..2 {
                let output = ctx.run(egui::RawInput::default(), |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        ui.set_min_size(egui::vec2(1800.0, 12000.0));
                        crate::site_ui::motion_envelopes(ui, &projected, site, view);
                    });
                });
                if let Some(tree) = output.platform_output.accesskit_update {
                    text = tree
                        .nodes
                        .iter()
                        .flat_map(|(_, n)| [n.label(), n.value()])
                        .flatten()
                        .collect::<Vec<_>>()
                        .join(" ")
                        .to_lowercase();
                    unavailable = tree
                        .nodes
                        .iter()
                        .filter(|(_, n)| {
                            n.value() == Some("unavailable") && n.children().is_empty()
                        })
                        .count();
                }
            }
            (text, unavailable)
        };
        let (text, available_missing_values) = render(&backend);
        assert!(available_missing_values < p.pairs.len() * 4);
        for phrase in [
            "submitted maximum",
            "basis conflicts",
            "original reference",
            "total uncertainty and covariance",
            "unknown",
            "does not bound actual shaking",
        ] {
            assert!(text.contains(phrase), "{phrase}: {text}");
        }
        for view in [
            crate::client::BackendView {
                clock: Some(eew_protocol::ClockState {
                    state: eew_protocol::ClockRunState::Stalled,
                    ..backend.clock.ok_or("clock")?
                }),
                ..backend.clone()
            },
            crate::client::BackendView {
                clock: None,
                ..backend.clone()
            },
            crate::client::BackendView {
                connection: crate::client::Connection::Connecting,
                ..backend.clone()
            },
            crate::client::BackendView {
                clock: Some(eew_protocol::ClockState {
                    data_time_utc: raw.expiry_utc,
                    ..backend.clock.ok_or("clock")?
                }),
                ..backend.clone()
            },
        ] {
            let (_, count) = render(&view);
            assert!(
                count >= p.pairs.len() * 4,
                "held amplitudes/separation must be withheld"
            );
        }
        Ok(())
    }
    #[test]
    fn map_alert_draws_a_direct_field_only_once_shaking_is_perceptible() {
        use eew_products::direct_motion::{
            self, DirectMotionNowcast, MotionMeasure, NowcastConfig, NowcastInput,
        };
        let build = |peak: f64| {
            let mut parent = motion_fixture();
            parent.payload["location"] =
                serde_json::json!({"latitude_deg":35.0,"longitude_deg":-117.05,"depth_km":0.0});
            for axis in [
                "z_up",
                "north",
                "east",
                "horizontal_vector",
                "three_component_vector",
            ] {
                parent.payload["pga"]["peaks"][axis] = serde_json::json!(peak);
            }
            let motion: eew_products::ground_motion_v2::StationMotionObservation =
                serde_json::from_value(parent.payload.clone()).unwrap();
            let now = parent.created_utc.unix_nanos();
            let config = NowcastConfig {
                grid: eew_products::grid::Grid::new(
                    "direct-fixture",
                    34.9,
                    35.1,
                    -117.1,
                    -116.9,
                    1,
                    2,
                )
                .unwrap(),
                radius_km: 1.0,
                decay_exponent: 1.2,
                extrapolation_radius_km: 1.0,
                maximum_data_age_nanos: 10_000_000_000,
            };
            let inputs = vec![NowcastInput {
                site_id: "test.station".to_owned(),
                motion,
                revision: 1,
                payload_sha256: "f".repeat(64),
                expiry_unix_nanos: now + 10_000_000_000,
            }];
            let frame = DirectMotionNowcast {
                live_timing: None,
                schema_version: direct_motion::SCHEMA.to_owned(),
                product_id: "direct.fixture".to_owned(),
                revision: 1,
                model_id: direct_motion::MODEL_ID.to_owned(),
                configuration_sha256: "a".repeat(64),
                cells: direct_motion::compute_cells(
                    &config,
                    MotionMeasure::Pga,
                    now,
                    &inputs,
                    false,
                )
                .unwrap(),
                config,
                measure: MotionMeasure::Pga,
                session_start_unix_nanos: now,
                available_at_unix_nanos: now,
                expiry_unix_nanos: now + 10_000_000_000,
                inputs,
                include_mmi: false,
                mmi_coefficient_bits_sha256: None,
                experimental: true,
                warning_capability: false,
                qualification: direct_motion::QUALIFICATION.to_owned(),
            };
            let mut item = envelope(
                "direct.fixture",
                ProductKind::GroundMotionGrid,
                Lifecycle::Active,
                serde_json::to_value(&frame).unwrap(),
            );
            item.payload_schema_version = direct_motion::SCHEMA.to_owned();
            item.producer.configuration_sha256 = Sha256Hex::parse(&"a".repeat(64)).unwrap();
            item.expiry_utc = Some(ProtocolTimestamp::from_utc(
                UtcTimestamp::from_unix_nanos(frame.expiry_unix_nanos).unwrap(),
            ));
            Projected::from_envelopes(std::slice::from_ref(&item))
        };
        // Station noise of 0.1 cm/s2 is far below weak shaking.
        let quiet = build(0.001);
        assert_eq!(quiet.direct_nowcasts().len(), 1);
        assert!(!quiet.direct_field_perceptible(eew_viz::ramp::Measure::Pga));
        // 0.05 m/s2 (about 0.5 %g) is weak, felt shaking.
        let felt = build(0.05);
        assert!(felt.direct_field_perceptible(eew_viz::ramp::Measure::Pga));
        assert!(!felt.direct_field_perceptible(eew_viz::ramp::Measure::Pgv));
        assert!((super::PERCEPTIBLE_PGA_SI - 0.016_67).abs() < 0.000_01);
    }

    #[test]
    fn multi_station_direct_field_requires_spatial_corroboration_to_suppress_single_station_spikes()
    {
        use eew_products::direct_motion::{
            self, DirectMotionNowcast, MotionMeasure, NowcastConfig, NowcastInput,
        };

        let make_station = |site_id: &str, lat: f64, lon: f64, peak: f64| -> NowcastInput {
            let mut parent = motion_fixture();
            parent.payload["observation_id"] = serde_json::json!(format!("obs.{site_id}"));
            parent.payload["station_id"] = serde_json::json!(format!("{site_id}.00"));
            parent.payload["location"] =
                serde_json::json!({"latitude_deg": lat, "longitude_deg": lon, "depth_km": 0.0});
            for axis in [
                "z_up",
                "north",
                "east",
                "horizontal_vector",
                "three_component_vector",
            ] {
                parent.payload["pga"]["peaks"][axis] = serde_json::json!(peak);
            }
            let motion: eew_products::ground_motion_v2::StationMotionObservation =
                serde_json::from_value(parent.payload.clone()).unwrap();
            let now = parent.created_utc.unix_nanos();
            NowcastInput {
                site_id: site_id.to_owned(),
                motion,
                revision: 1,
                payload_sha256: "f".repeat(64),
                expiry_unix_nanos: now + 10_000_000_000,
            }
        };

        let build = |inputs: Vec<NowcastInput>| {
            let now = inputs[0].motion.available_at_utc.unix_nanos();
            let config = NowcastConfig {
                grid: eew_products::grid::Grid::new(
                    "direct-multi-fixture",
                    32.5,
                    36.0,
                    -119.5,
                    -115.5,
                    4,
                    4,
                )
                .unwrap(),
                radius_km: 80.0,
                decay_exponent: 1.0,
                extrapolation_radius_km: 20.0,
                maximum_data_age_nanos: 25_000_000_000,
            };
            let frame = DirectMotionNowcast {
                live_timing: None,
                schema_version: direct_motion::SCHEMA.to_owned(),
                product_id: "direct.multi".to_owned(),
                revision: 1,
                model_id: direct_motion::MODEL_ID.to_owned(),
                configuration_sha256: "a".repeat(64),
                cells: direct_motion::compute_cells(
                    &config,
                    MotionMeasure::Pga,
                    now,
                    &inputs,
                    false,
                )
                .unwrap(),
                config,
                measure: MotionMeasure::Pga,
                session_start_unix_nanos: now,
                available_at_unix_nanos: now,
                expiry_unix_nanos: now + 10_000_000_000,
                inputs,
                include_mmi: false,
                mmi_coefficient_bits_sha256: None,
                experimental: true,
                warning_capability: false,
                qualification: direct_motion::QUALIFICATION.to_owned(),
            };
            let mut item = envelope(
                "direct.multi",
                ProductKind::GroundMotionGrid,
                Lifecycle::Active,
                serde_json::to_value(&frame).unwrap(),
            );
            item.payload_schema_version = direct_motion::SCHEMA.to_owned();
            item.producer.configuration_sha256 = Sha256Hex::parse(&"a".repeat(64)).unwrap();
            item.expiry_utc = Some(ProtocolTimestamp::from_utc(
                UtcTimestamp::from_unix_nanos(frame.expiry_unix_nanos).unwrap(),
            ));
            Projected::from_envelopes(std::slice::from_ref(&item))
        };

        // Cell centers of the 4x4 grid are at latitudes 32.9375, 33.8125,
        // 34.6875, 35.5625 and longitudes -119.0, -118.0, -117.0, -116.0.
        let has_perceptible_cell = |projected: &Projected| {
            projected
                .direct_nowcast(eew_viz::ramp::Measure::Pga)
                .is_some_and(|frame| {
                    frame.cells.iter().any(|cell| {
                        cell.value_si
                            .is_some_and(|value| value >= super::PERCEPTIBLE_PGA_SI)
                    })
                })
        };

        // Single-station cultural spike (even strong 0.50 m/s^2 right on a cell
        // center) while nearby station is quiet must not pop up the Map + alert
        // shaking field, even though a cell exceeds PERCEPTIBLE_PGA_SI.
        let single_spike = build(vec![
            make_station("CI.USC", 33.82, -118.0, 0.50),
            make_station("CI.DEC", 33.90, -117.95, 0.001),
        ]);
        assert!(has_perceptible_cell(&single_spike));
        assert!(!single_spike.direct_field_perceptible(eew_viz::ramp::Measure::Pga));

        // Two unrelated stations > 150 km apart spiking at the same instant
        // (~346 km between 35.56/-119.0 and 32.94/-117.0) stay suppressed.
        let distant_spikes = build(vec![
            make_station("CI.VOG", 35.56, -119.0, 0.50),
            make_station("CI.BAR", 32.94, -117.0, 0.50),
        ]);
        assert!(has_perceptible_cell(&distant_spikes));
        assert!(!distant_spikes.direct_field_perceptible(eew_viz::ramp::Measure::Pga));

        // Two nearby stations both below station corroboration floor (0.03 m/s^2)
        // stay suppressed even if a cell right at one exceeds 0.0167 m/s^2.
        let mild_noise = build(vec![
            make_station("CI.USC", 33.8125, -118.0, 0.03),
            make_station("CI.DEC", 33.90, -117.95, 0.03),
        ]);
        assert!(has_perceptible_cell(&mild_noise));
        assert!(!mild_noise.direct_field_perceptible(eew_viz::ramp::Measure::Pga));

        // Two nearby stations (~11 km apart) both experiencing felt shaking
        // (>= 0.05 m/s^2) with a perceptible grid cell display immediately.
        let corroborated = build(vec![
            make_station("CI.USC", 33.82, -118.0, 0.40),
            make_station("CI.DEC", 33.90, -117.95, 0.10),
        ]);
        assert!(has_perceptible_cell(&corroborated));
        assert!(corroborated.direct_field_perceptible(eew_viz::ramp::Measure::Pga));
    }

    #[test]
    fn direct_motion_reader_map_inspector_and_accessibility_keep_zero_missing_and_unknown() {
        use eew_products::direct_motion::{
            self, DirectMotionNowcast, MotionMeasure, NowcastConfig, NowcastInput,
        };
        use eew_viz::{
            inspect::{CellValue, Hold},
            layout::Rect,
            ramp::Measure,
            raster::Command,
        };
        let mut parent = motion_fixture();
        parent.payload["location"] =
            serde_json::json!({"latitude_deg":35.0,"longitude_deg":-117.05,"depth_km":0.0});
        let motion: eew_products::ground_motion_v2::StationMotionObservation =
            serde_json::from_value(parent.payload.clone()).unwrap();
        let now = parent.created_utc.unix_nanos();
        let config = NowcastConfig {
            grid: eew_products::grid::Grid::new("direct-fixture", 34.9, 35.1, -117.1, -116.9, 1, 2)
                .unwrap(),
            radius_km: 1.0,
            decay_exponent: 1.2,
            extrapolation_radius_km: 1.0,
            maximum_data_age_nanos: 10_000_000_000,
        };
        let inputs = vec![NowcastInput {
            site_id: "test.station".to_owned(),
            motion,
            revision: 1,
            payload_sha256: "f".repeat(64),
            expiry_unix_nanos: now + 10_000_000_000,
        }];
        let frame = DirectMotionNowcast {
            live_timing: None,
            schema_version: direct_motion::SCHEMA.to_owned(),
            product_id: "direct.fixture".to_owned(),
            revision: 1,
            model_id: direct_motion::MODEL_ID.to_owned(),
            configuration_sha256: "a".repeat(64),
            cells: direct_motion::compute_cells(&config, MotionMeasure::Pga, now, &inputs, false)
                .unwrap(),
            config,
            measure: MotionMeasure::Pga,
            session_start_unix_nanos: now,
            available_at_unix_nanos: now,
            expiry_unix_nanos: now + 10_000_000_000,
            inputs,
            include_mmi: false,
            mmi_coefficient_bits_sha256: None,
            experimental: true,
            warning_capability: false,
            qualification: direct_motion::QUALIFICATION.to_owned(),
        };
        frame.validate().unwrap();
        assert_eq!(frame.cells[0].value_si, Some(0.0));
        assert_eq!(frame.cells[1].value_si, None);
        let original = serde_json::to_value(&frame).unwrap();
        let mut item = envelope(
            "direct.fixture",
            ProductKind::GroundMotionGrid,
            Lifecycle::Active,
            original.clone(),
        );
        item.payload_schema_version = direct_motion::SCHEMA.to_owned();
        item.producer.configuration_sha256 = Sha256Hex::parse(&"a".repeat(64)).unwrap();
        item.expiry_utc = Some(ProtocolTimestamp::from_utc(
            UtcTimestamp::from_unix_nanos(frame.expiry_unix_nanos).unwrap(),
        ));
        let projected = Projected::from_envelopes(std::slice::from_ref(&item));
        assert_eq!(projected.direct_nowcasts().len(), 1);
        assert!(projected.motions().is_empty());
        let viewport = Rect::new(0.0, 0.0, 640.0, 480.0);
        let camera = crate::scene::fitted_camera(&projected, viewport, 1.0)
            .unwrap()
            .unwrap();
        let layers = eew_viz::layers::LayerSet::default();
        let options = crate::scene::SceneOptions {
            cell_edges: true,
            measure: Measure::Pga,
            layers: &layers,
            pinned: None,
            show_sites: true,
            selected_site_id: None,
            selected_motion_id: None,
        };
        let scene = crate::scene::build(&projected, Some(&camera), viewport, 0.0, options);
        assert_eq!(
            scene
                .commands()
                .iter()
                .filter(|c| matches!(c, Command::FieldCell { .. }))
                .count(),
            1
        );
        let expired = crate::scene::build(&projected, Some(&camera), viewport, 10.0, options);
        assert!(
            !expired
                .commands()
                .iter()
                .any(|c| matches!(c, Command::FieldCell { .. }))
        );
        // A product occupies its native extent even under another grid's transform.
        let outer =
            eew_products::grid::Grid::new("outer", 34.5, 35.5, -117.5, -116.5, 4, 4).unwrap();
        let outer_transform =
            eew_viz::camera::DisplayTransform::fit_grid(&outer, viewport, 1.0).unwrap();
        let mut native_scene =
            eew_viz::raster::Scene::new(640, 480, eew_viz::tokens::neutral::CANVAS);
        eew_viz::fields::push_direct_motion_nowcast(
            &mut native_scene,
            &outer_transform,
            &frame,
            0.0,
            &eew_viz::fields::FieldOptions::default(),
        );
        let rectangle = native_scene
            .commands()
            .iter()
            .find(|c| matches!(c, Command::FieldCell { .. }))
            .unwrap();
        let northwest = outer_transform.project(
            frame.config.grid.max_latitude_deg(),
            frame.config.grid.min_longitude_deg(),
        );
        if let Command::FilledRect {
            x,
            y,
            width,
            height,
            ..
        } = rectangle
        {
            assert!((*x - northwest.x).abs() < 1e-5 && (*y - northwest.y).abs() < 1e-5);
            assert!(
                *width < outer_transform.content().width / 4.0
                    && *height < outer_transform.content().height / 2.0
            );
        }
        let transform = crate::scene::map_projection(&projected, Some(&camera)).unwrap();
        let focus = crate::scene::Focus {
            point: transform.project_point(&frame.config.grid.cell_center(0, 0).unwrap()),
            hold: Hold::Pinned,
        };
        let inspection =
            crate::scene::inspect(&projected, Some(&camera), Some(0.0), &focus, Measure::Pga)
                .unwrap();
        let row = inspection
            .products
            .iter()
            .find(|r| r.kind == eew_products::ground_motion::ProductKind::DirectObservedNowcast)
            .unwrap()
            .availability
            .present()
            .unwrap();
        assert_eq!(
            row.value,
            CellValue::ReportedUnknownUncertainty { value: 0.0 }
        );
        assert_eq!(row.units, "m/s^2");
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        crate::apply_theme(&ctx);
        ctx.enable_accesskit();
        let mut text = String::new();
        for _ in 0..2 {
            let output = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.set_min_size(egui::vec2(1800.0, 8000.0));
                    crate::views::products(ui, &projected, 0.0, Measure::Pga, &layers);
                });
            });
            if let Some(tree) = output.platform_output.accesskit_update {
                text = tree
                    .nodes
                    .iter()
                    .flat_map(|(_, n)| [n.label(), n.value()])
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .to_lowercase();
            }
        }
        assert!(text.contains("local envelope from station observations"));
        assert!(text.contains("unknown spatial and total uncertainty"));
        assert_eq!(
            item.payload, original,
            "display never mutates scientific values"
        );
        for (pointer, value) in [
            ("/cells/0/value_si", serde_json::json!(1.0)),
            ("/cells/0/total_sigma_ln", serde_json::json!(0.8)),
            ("/cells/0/oldest_data_age_nanos", serde_json::json!(0)),
            ("/warning_capability", serde_json::json!(true)),
        ] {
            let mut corrupt = item.clone();
            *corrupt.payload.pointer_mut(pointer).unwrap() = value;
            assert!(
                Projected::from_envelopes(&[corrupt])
                    .direct_nowcasts()
                    .is_empty(),
                "{pointer}"
            );
        }
        let mut live_frame = frame.clone();
        live_frame.schema_version = direct_motion::LIVE_SCHEMA.to_owned();
        live_frame.live_timing = Some(direct_motion::LiveTiming {
            evaluation_utc: UtcTimestamp::from_unix_nanos(now).unwrap(),
            evaluation_monotonic: eew_domain::MonotonicTimestamp::from_nanos(10),
            completed_utc: UtcTimestamp::from_unix_nanos(now).unwrap(),
            completed_monotonic: eew_domain::MonotonicTimestamp::from_nanos(10),
            expiry_monotonic: eew_domain::MonotonicTimestamp::from_nanos(10_000_000_010),
            clock_basis: direct_motion::LIVE_CLOCK_BASIS.to_owned(),
            data_age_qualified: false,
        });
        live_frame.validate().unwrap();
        let mut live_item = item.clone();
        live_item.payload_schema_version = direct_motion::LIVE_SCHEMA.to_owned();
        live_item.payload = serde_json::to_value(&live_frame).unwrap();
        let received = std::time::Instant::now();
        let mut backend = crate::client::BackendView {
            mode: Some(eew_protocol::BackendMode::LiveShadow),
            connection: crate::client::Connection::Compatible,
            products: vec![live_item.clone()].into(),
            latest_publication_monotonic: Some(eew_domain::MonotonicTimestamp::from_nanos(10)),
            publication_received_at: received,
            ..Default::default()
        };
        let visible = Projected::from_backend(&backend, received);
        assert_eq!(visible.direct_nowcasts().len(), 1);
        let live_camera = crate::scene::fitted_camera(&visible, viewport, 1.0)
            .unwrap()
            .unwrap();
        let transform = crate::scene::map_projection(&visible, Some(&live_camera)).unwrap();
        let focus = crate::scene::Focus {
            point: transform.project_point(&visible.grid().unwrap().cell_center(0, 0).unwrap()),
            hold: eew_viz::inspect::Hold::Pinned,
        };
        let live_inspection =
            crate::scene::inspect(&visible, Some(&live_camera), None, &focus, Measure::Pga)
                .unwrap();
        assert!(
            live_inspection
                .provenance
                .iter()
                .any(|entry| entry.name == "Scenario" && entry.value == "Development live shadow")
        );
        let live_scene =
            crate::scene::build(&visible, Some(&live_camera), viewport, 1_000_000.0, options);
        assert!(
            live_scene
                .commands()
                .iter()
                .any(|c| matches!(c, Command::FieldCell { .. })),
            "a live field does not use the replay presentation clock"
        );
        for elapsed in [10, 11] {
            let hidden = Projected::from_backend(
                &backend,
                received + std::time::Duration::from_secs(elapsed),
            );
            assert!(hidden.direct_nowcasts().is_empty());
            assert!(!hidden.ledger[0].drawn);
            assert!(hidden.ledger[0].display_withheld_reason.is_some());
            assert_eq!(
                backend.products.as_ref(),
                vec![live_item.clone()].as_slice()
            );
        }
        backend.latest_publication_monotonic = None;
        assert!(
            Projected::from_backend(&backend, received)
                .direct_nowcasts()
                .is_empty()
        );
        backend.latest_publication_monotonic = Some(eew_domain::MonotonicTimestamp::from_nanos(10));
        backend.connection = crate::client::Connection::Disconnected { since: received };
        assert!(
            Projected::from_backend(&backend, received)
                .direct_nowcasts()
                .is_empty()
        );
        assert_eq!(backend.products.as_ref(), vec![live_item].as_slice());
        item.lifecycle = Lifecycle::Expired;
        item.status_reason = Some("expired".to_owned());
        assert!(
            Projected::from_envelopes(&[item])
                .direct_nowcasts()
                .is_empty()
        );
    }

    pub(super) fn live_motion_fixture() -> ProductEnvelope {
        let mut item = motion_fixture();
        let completed = eew_core::ClockReading {
            utc: eew_domain::ServerReceiptTimestamp::new(item.created_utc.utc()),
            monotonic: eew_domain::MonotonicTimestamp::from_nanos(1_000_000_000),
        };
        let mut started = completed;
        // UTC moved backwards during processing; monotonic is authoritative.
        started.utc = eew_domain::ServerReceiptTimestamp::new(
            eew_domain::UtcTimestamp::from_unix_nanos(
                item.created_utc.unix_nanos() + 1_000_000_000,
            )
            .unwrap(),
        );
        started.monotonic = eew_domain::MonotonicTimestamp::from_nanos(900_000_000);
        item.payload["motion_processing_started"] = serde_json::to_value(started).unwrap();
        item.payload["motion_processing_completed"] = serde_json::to_value(completed).unwrap();
        item.payload["lease_clock_basis"] =
            serde_json::json!("same-process monotonic; host UTC presentation unqualified");
        item.expiry_utc = Some(ProtocolTimestamp::from_utc(
            eew_domain::UtcTimestamp::from_unix_nanos(
                item.created_utc.unix_nanos() + 30_000_000_000,
            )
            .unwrap(),
        ));
        item
    }

    #[test]
    fn live_motion_lease_withholds_all_values_at_original_boundary_without_mutating_body() {
        let item = live_motion_fixture();
        let received = std::time::Instant::now();
        let mut backend = crate::client::BackendView {
            mode: Some(eew_protocol::BackendMode::LiveShadow),
            connection: crate::client::Connection::Compatible,
            products: vec![item.clone()].into(),
            latest_publication_monotonic: Some(eew_domain::MonotonicTimestamp::from_nanos(
                1_000_000_000,
            )),
            publication_received_at: received,
            ..Default::default()
        };
        let visible = Projected::from_backend(&backend, received);
        assert_eq!(visible.station_motion().len(), 1);
        assert_eq!(
            super::live::next_repaint_after(&backend, received),
            Some(std::time::Duration::from_secs(30))
        );
        assert_eq!(
            super::live::next_repaint_after(
                &backend,
                received + std::time::Duration::from_secs(29)
            ),
            Some(std::time::Duration::from_secs(1))
        );
        for elapsed in [30, 31] {
            let hidden = Projected::from_backend(
                &backend,
                received + std::time::Duration::from_secs(elapsed),
            );
            assert!(hidden.station_motion().is_empty());
            assert_eq!(hidden.display_withheld_count(), 1);
            assert!(
                hidden.undrawn().is_empty(),
                "withheld is distinct from an unimplemented view"
            );
            assert!(!hidden.ledger[0].drawn);
            let text = motion_selection_text(&hidden, &item.product_id);
            assert!(text.contains("lease elapsed"));
            assert!(!text.contains("0.000000e0"));
        }
        assert_eq!(backend.products.as_ref(), vec![item.clone()].as_slice());
        for boundary in [
            None,
            Some(eew_domain::MonotonicTimestamp::from_nanos(999_999_999)),
        ] {
            backend.latest_publication_monotonic = boundary;
            assert!(
                Projected::from_backend(&backend, received)
                    .station_motion()
                    .is_empty()
            );
        }
        backend.latest_publication_monotonic =
            Some(eew_domain::MonotonicTimestamp::from_nanos(1_000_000_000));
        backend.connection = crate::client::Connection::Disconnected { since: received };
        assert!(
            Projected::from_backend(&backend, received)
                .station_motion()
                .is_empty()
        );
        backend.connection = crate::client::Connection::Compatible;
        for field in [
            "motion_processing_completed",
            "motion_processing_started",
            "lease_clock_basis",
        ] {
            backend.products = vec![item.clone()].into();
            std::sync::Arc::make_mut(&mut backend.products)[0]
                .payload
                .as_object_mut()
                .unwrap()
                .remove(field);
            assert!(
                Projected::from_backend(&backend, received)
                    .station_motion()
                    .is_empty(),
                "{field}"
            );
        }
        let mut corrupt = item.clone();
        corrupt.payload["motion_processing_completed"]["utc"] =
            serde_json::json!(item.created_utc.unix_nanos() + 1);
        assert!(super::live::motion_lease(&corrupt).is_none());
        corrupt = item.clone();
        corrupt.payload["motion_processing_started"]["monotonic"] =
            serde_json::json!(1_000_000_001_u64);
        assert!(super::live::motion_lease(&corrupt).is_none());
        corrupt = item.clone();
        corrupt.expiry_utc = Some(item.created_utc);
        assert!(super::live::motion_lease(&corrupt).is_none());
        // Historical /2 reading remains supported without live timing extensions.
        assert_eq!(
            Projected::from_envelopes(&[motion_fixture()])
                .station_motion()
                .len(),
            1
        );
    }

    fn motion_selection_text(view: &Projected, selected: &OpaqueId) -> String {
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        crate::apply_theme(&ctx);
        ctx.enable_accesskit();
        let mut readable = String::new();
        for _ in 0..2 {
            let output = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.set_min_size(egui::vec2(1200.0, 800.0));
                    crate::motion_ui::inspector(ui, view, Some(selected));
                    crate::motion_ui::selector(ui, view, Some(selected));
                    crate::panels::track_summary(ui, view);
                });
            });
            if let Some(tree) = output.platform_output.accesskit_update {
                readable = tree
                    .nodes
                    .iter()
                    .flat_map(|(_, n)| [n.label(), n.value()])
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .to_lowercase();
            }
        }
        readable
    }

    #[test]
    fn same_archive_cut_keeps_selected_station_motion_provenance_separate() {
        use eew_protocol::{
            BackendMode, ClockRunState, ClockState, LineageKind, LineageReference, Rate,
        };

        let authored = |name: &str, seed: u8| {
            let mut product = motion_fixture();
            product.product_id = id(&format!("authored.motion.{name}"));
            product.payload["observation_id"] = product.product_id.as_str().into();
            product.payload["station_id"] = format!("Authored station {name}").into();
            let hashes: Vec<_> = (seed..seed + 6)
                .map(|byte| format!("{byte:02x}").repeat(32))
                .collect();
            product.payload["pipeline_configuration_sha256"] = hashes[0].clone().into();
            product.producer.configuration_sha256 = Sha256Hex::parse(&hashes[1]).unwrap();
            for (input, response) in product.payload["inputs"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .zip(&hashes[2..5])
            {
                input["response_sha256"] = response.clone().into();
            }
            let model = id(&format!("authored.model.{name}"));
            product.lineage = vec![
                LineageReference {
                    kind: LineageKind::Model,
                    id: model.clone(),
                    sha256: Some(Sha256Hex::parse(&hashes[5]).unwrap()),
                },
                LineageReference {
                    kind: LineageKind::CaptureSegment,
                    id: id("authored.capture"),
                    sha256: None,
                },
            ];
            let mut visible = hashes;
            visible.push(model.as_str().to_owned());
            (product, visible)
        };
        let (first, first_visible) = authored("alpha", 1);
        let (second, second_visible) = authored("beta", 11);
        let backend = crate::client::BackendView {
            mode: Some(BackendMode::ArchiveReplay),
            connection: crate::client::Connection::Compatible,
            clock: Some(ClockState {
                state: ClockRunState::Paused,
                observed_at_utc: first.created_utc,
                data_time_utc: Some(first.created_utc),
                replay_position_ns: Some(0),
                clock_uncertainty_ns: 0,
                rate: Rate::ORIGINAL,
            }),
            products: vec![first.clone(), second.clone()].into(),
            ..Default::default()
        };
        let view = Projected::from_backend(&backend, std::time::Instant::now());
        assert_eq!(view.station_motion().len(), 2);
        for (selected, belongs, other) in [
            (&first.product_id, &first_visible, &second_visible),
            (&second.product_id, &second_visible, &first_visible),
        ] {
            let ctx = egui::Context::default();
            crate::install_fonts(&ctx);
            crate::apply_theme(&ctx);
            ctx.enable_accesskit();
            ctx.style_mut(|style| style.animation_time = 0.0);
            let render = |events| {
                ctx.run(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(960.0, 1_800.0),
                        )),
                        events,
                        ..Default::default()
                    },
                    |ctx| {
                        egui::CentralPanel::default().show(ctx, |ui| {
                            crate::motion_ui::inspector(ui, &view, Some(selected));
                        });
                    },
                )
            };
            let collapsed = render(Vec::new()).platform_output.accesskit_update.unwrap();
            let disclosure = collapsed
                .nodes
                .iter()
                .find_map(|(id, node)| {
                    (node.label() == Some("Original window and inputs")).then_some(*id)
                })
                .expect("accessible original input disclosure");
            let output = render(vec![egui::Event::AccessKitActionRequest(
                accesskit::ActionRequest {
                    action: accesskit::Action::Click,
                    target: disclosure,
                    data: None,
                },
            )]);
            let tree = output.platform_output.accesskit_update.unwrap();
            let readable = tree
                .nodes
                .iter()
                .flat_map(|(_, node)| [node.label(), node.value()])
                .flatten()
                .collect::<Vec<_>>()
                .join(" ");
            assert!(
                readable.contains("Original window and inputs"),
                "{readable}"
            );
            for expected in belongs {
                assert!(
                    readable.contains(expected),
                    "missing {expected}: {readable}"
                );
            }
            for unrelated in other {
                assert!(
                    !readable.contains(unrelated),
                    "cross-station {unrelated}: {readable}"
                );
            }
            assert!(!readable.contains("authored.capture"), "{readable}");
        }
    }

    #[test]
    fn unavailable_motion_keeps_original_response_evidence_in_its_own_revision() {
        use eew_backend::live_station::motion::ResponseEligibility;

        let mut healthy = motion_fixture();
        let mut refused = healthy.clone();
        refused.revision = Revision::new(2).unwrap();
        let now = refused.created_utc.unix_nanos();
        refused.payload["pga"]["peaks"] = serde_json::Value::Null;
        refused.payload["pga"]["valid_grid_start_utc"] = serde_json::Value::Null;
        refused.payload["pga"]["valid_grid_end_exclusive_utc"] = serde_json::Value::Null;
        refused.payload["pga"]["valid_sample_count"] = 0.into();
        refused.payload["pga"]["unavailable_reason"] = "canonical_input_unavailable".into();
        refused.payload["inputs"] = serde_json::json!([]);
        refused.payload["response_eligibility"] = serde_json::json!({
            "window_start_utc": now - 1_000_000_000,
            "window_end_exclusive_utc": now,
            "incomplete_component_coverage": true,
            "channels": [{
                "canonical_source": "test.Z",
                "capture_record_id": "capture.test.Z",
                "metadata_snapshot_sha256": "a".repeat(64),
                "metadata_epoch_sha256": "b".repeat(64),
                "response_sha256": "c".repeat(64),
                "correction": {"state":"unavailable","reason":{
                    "reason":"bounded_full_response_rejected",
                    "detail":{"rejection":"no_registered_candidate"}
                }},
                "validity": null
            }]
        });
        let channel = &refused.payload["response_eligibility"]["channels"][0];
        refused.payload["waveform_health"] = serde_json::json!({"component_window": {
            "record_start_utc": now - 1_000_000_000,
            "record_end_exclusive_utc": now,
            "components": [{"normalization": {
                "canonical_source": channel["canonical_source"],
                "capture_record_id": channel["capture_record_id"],
                "metadata_snapshot_sha256": channel["metadata_snapshot_sha256"],
                "metadata_epoch_sha256": channel["metadata_epoch_sha256"],
                "response_sha256": channel["response_sha256"],
            }}],
        }});
        let view = Projected::from_envelopes(std::slice::from_ref(&refused));
        let selected = &view.station_motion()[0];
        assert!(selected.payload.pga.peaks.is_none());
        assert!(selected.payload.pgv.peaks.is_none());
        assert!(selected.payload.inputs.is_empty());
        let evidence = view
            .station_motion_provenance(selected)
            .unwrap()
            .response_eligibility
            .as_ref()
            .unwrap();
        assert!(evidence.incomplete_component_coverage);
        assert_eq!(evidence.channels[0].canonical_source, "test.Z");
        assert_eq!(
            crate::panels::response_correction_reason(&evidence.channels[0].correction["reason"])
                .as_deref(),
            Some("No registered correction candidate passed")
        );
        healthy.revision = Revision::new(3).unwrap();
        let newer = Projected::from_envelopes(&[healthy]);
        assert!(newer.station_motion_provenance(selected).is_none());
        assert!(
            newer
                .station_motion_provenance(&newer.station_motion()[0])
                .unwrap()
                .response_eligibility
                .is_none()
        );
        let healthy = &newer.station_motion()[0].payload;
        assert!(ResponseEligibility::from_payload(&refused.payload, healthy).is_none());
        let mut wrong_record = refused.payload.clone();
        wrong_record["response_eligibility"]["channels"][0]["capture_record_id"] =
            "capture.test.other".into();
        assert!(ResponseEligibility::from_payload(&wrong_record, &selected.payload).is_none());
        refused.payload["response_eligibility"]["window_start_utc"] = (now - 1).into();
        assert!(ResponseEligibility::from_payload(&refused.payload, &selected.payload).is_none());
    }

    #[test]
    fn selected_motion_inputs_remain_visible_in_a_short_or_narrow_inspector() {
        let original = motion_fixture();
        let view = Projected::from_envelopes(std::slice::from_ref(&original));
        for size in [
            egui::vec2(336.0, 380.0),
            egui::vec2(280.0, 380.0),
            egui::vec2(280.0, 260.0),
        ] {
            let ctx = egui::Context::default();
            crate::install_fonts(&ctx);
            crate::apply_theme(&ctx);
            let mut visible = false;
            let mut pga_visible = false;
            for _ in 0..3 {
                let output = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                        ..Default::default()
                    },
                    |ctx| {
                        egui::CentralPanel::default().show(ctx, |ui| {
                            crate::motion_ui::inspector(ui, &view, Some(&original.product_id));
                        });
                    },
                );
                visible = output.shapes.iter().any(|clipped| {
                    if let egui::epaint::Shape::Text(text) = &clipped.shape {
                        text.galley.job.text == "Original window and inputs"
                            && clipped.clip_rect.contains(text.pos)
                            && clipped.clip_rect.contains(text.pos + text.galley.size())
                    } else {
                        false
                    }
                });
                pga_visible = output.shapes.iter().any(|clipped| {
                    if let egui::epaint::Shape::Text(text) = &clipped.shape {
                        text.galley.job.text == "0.000000e0 m/s^2 (three-component vector)"
                            && clipped.clip_rect.contains(text.pos)
                            && clipped.clip_rect.contains(text.pos + text.galley.size())
                    } else {
                        false
                    }
                });
            }
            assert!(visible, "original inputs are clipped at {size:?}");
            assert!(pga_visible, "PGA is clipped at {size:?}; {visible}");
        }
    }

    #[test]
    fn short_motion_values_scroll_from_keyboard_focus_without_replay_actions() {
        let original = motion_fixture();
        let view = Projected::from_envelopes(std::slice::from_ref(&original));
        for (size, area) in [
            (egui::vec2(280.0, 260.0), "motion-inspector-values"),
            (egui::vec2(280.0, 260.0) / 1.5, "motion-inspector-short"),
        ] {
            let ctx = egui::Context::default();
            crate::install_fonts(&ctx);
            crate::apply_theme(&ctx);
            let area_id = std::cell::Cell::new(egui::Id::NULL);
            let draw = |key: Option<egui::Key>| {
                ctx.run(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                        events: key
                            .map(|key| egui::Event::Key {
                                key,
                                physical_key: None,
                                pressed: true,
                                repeat: false,
                                modifiers: egui::Modifiers::NONE,
                            })
                            .into_iter()
                            .collect(),
                        ..Default::default()
                    },
                    |ctx| {
                        egui::CentralPanel::default().show(ctx, |ui| {
                            area_id.set(ui.make_persistent_id(egui::Id::new(area)));
                            crate::motion_ui::inspector(ui, &view, Some(&original.product_id));
                        });
                        assert!(crate::pressed_actions(ctx, None).is_empty());
                    },
                )
            };
            drop(draw(None));
            drop(draw(None));
            let focus_id = area_id.get().with("keyboard");
            for _ in 0..8 {
                drop(draw(Some(egui::Key::Tab)));
                drop(draw(None));
                if ctx.memory(egui::Memory::focused) == Some(focus_id) {
                    break;
                }
            }
            assert_eq!(ctx.memory(egui::Memory::focused), Some(focus_id));
            drop(draw(Some(egui::Key::ArrowDown)));
            assert!(
                egui::scroll_area::State::load(&ctx, area_id.get())
                    .unwrap()
                    .offset
                    .y
                    > 0.0
            );
            for _ in 0..10 {
                drop(draw(Some(egui::Key::PageDown)));
            }
            let output = draw(None);
            assert!(output.shapes.iter().any(|clipped| {
                if let egui::epaint::Shape::Text(text) = &clipped.shape {
                    text.galley.job.text == "Unknown calibrated uncertainty"
                        && clipped.clip_rect.contains(text.pos)
                        && clipped.clip_rect.contains(text.pos + text.galley.size())
                } else {
                    false
                }
            }));
            for _ in 0..10 {
                drop(draw(Some(egui::Key::PageUp)));
            }
            assert_eq!(
                egui::scroll_area::State::load(&ctx, area_id.get())
                    .unwrap()
                    .offset
                    .y,
                0.0
            );
            drop(draw(Some(egui::Key::Tab)));
            assert_ne!(ctx.memory(egui::Memory::focused), Some(focus_id));
        }
    }

    #[test]
    fn selected_motion_summary_stays_visible_while_inputs_scroll_and_target_changes_reset() {
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        crate::apply_theme(&ctx);
        ctx.enable_accesskit();
        ctx.style_mut(|style| style.animation_time = 0.0);
        let mut first = motion_fixture();
        let mut second = first.clone();
        second.product_id = id("motion.second");
        second.payload["observation_id"] = serde_json::json!(second.product_id.as_str());
        let scroll_id = std::cell::Cell::new(egui::Id::NULL);
        let draw = |view: &Projected, selected: Option<&OpaqueId>, events: Vec<egui::Event>| {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(336.0, 700.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        scroll_id
                            .set(ui.make_persistent_id(egui::Id::new("motion-inspector-inputs")));
                        crate::motion_ui::inspector(ui, view, selected);
                    });
                },
            )
        };
        let view = Projected::from_envelopes(&[first.clone(), second.clone()]);
        drop(draw(&view, Some(&first.product_id), vec![]));
        let output = draw(&view, Some(&first.product_id), vec![]);
        let inputs = output
            .platform_output
            .accesskit_update
            .unwrap()
            .nodes
            .into_iter()
            .find_map(|(_, node)| {
                (node.label() == Some("Original window and inputs")).then(|| node.bounds().unwrap())
            })
            .expect("the original-input disclosure is keyboard/accessibility reachable");
        #[expect(
            clippy::cast_possible_truncation,
            reason = "AccessKit bounds within the 336×700 test viewport become egui pointer coordinates"
        )]
        let point = egui::pos2(
            (inputs.x0 + inputs.x1) as f32 / 2.0,
            (inputs.y0 + inputs.y1) as f32 / 2.0,
        );
        drop(draw(
            &view,
            Some(&first.product_id),
            vec![
                egui::Event::PointerMoved(point),
                egui::Event::PointerButton {
                    pos: point,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos: point,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        ));
        let before = draw(&view, Some(&first.product_id), vec![]);
        // This is the real wheel input path, over the original-input viewport.
        drop(draw(
            &view,
            Some(&first.product_id),
            vec![
                egui::Event::PointerMoved(point + egui::vec2(0.0, 40.0)),
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0.0, -300.0),
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        ));
        let after = draw(&view, Some(&first.product_id), vec![]);
        fn visible_text(output: &egui::FullOutput, value: &str) -> egui::Pos2 {
            output
                .shapes
                .iter()
                .find_map(|clipped| {
                    if let egui::epaint::Shape::Text(text) = &clipped.shape
                        && text.galley.job.text == value
                        && clipped.clip_rect.contains(text.pos)
                    {
                        Some(text.pos)
                    } else {
                        None
                    }
                })
                .expect("the summary value remains visibly painted")
        }
        for value in [
            "test.station",
            "0.000000e0 m/s^2 (three-component vector)",
            "conversion_warmup",
        ] {
            assert_eq!(visible_text(&before, value), visible_text(&after, value));
        }
        // Inspect the actual persisted area, rather than inferring scrolling
        // merely from wheel delivery. One fixed area serves all observations.
        let scrolled = egui::scroll_area::State::load(&ctx, scroll_id.get()).unwrap();
        assert!(
            scrolled.offset.y > 0.0,
            "the input viewport must actually scroll"
        );
        first.revision = Revision::new(2).unwrap();
        for component in ["east", "horizontal_vector", "three_component_vector"] {
            first.payload["pga"]["peaks"][component] = serde_json::json!(1.0);
        }
        let revised = Projected::from_envelopes(&[first.clone(), second.clone()]);
        let output = draw(&revised, Some(&first.product_id), vec![]);
        visible_text(&output, "1.000000e0 m/s^2 (three-component vector)");
        assert!(
            egui::scroll_area::State::load(&ctx, scroll_id.get())
                .unwrap()
                .offset
                .y
                > 0.0
        );
        // Changing observation from the Stations selector moves the pointer
        // outside the input viewport; it must not inherit that area's offset.
        // The next identity is temporarily absent, then appears. Its reset
        // must survive the missing-product frame (and reset both areas).
        let absent = Projected::from_envelopes(std::slice::from_ref(&first));
        drop(draw(
            &absent,
            Some(&second.product_id),
            vec![egui::Event::PointerGone],
        ));
        drop(draw(&revised, Some(&second.product_id), vec![]));
        assert_eq!(
            egui::scroll_area::State::load(&ctx, scroll_id.get())
                .unwrap()
                .offset
                .y,
            0.0
        );
        drop(draw(&revised, Some(&first.product_id), vec![]));
        assert_eq!(
            egui::scroll_area::State::load(&ctx, scroll_id.get())
                .unwrap()
                .offset
                .y,
            0.0
        );
    }

    #[test]
    fn original_motion_map_selection_keeps_identity_location_missing_values_and_unknowns() {
        use eew_viz::{
            layout::Rect,
            raster::{Command, Point},
        };
        let mut envelopes = super::bundled_envelopes_for_tests(eew_backend::DURATION_NS);
        let base = Projected::from_envelopes(&envelopes);
        let location = base.grid().unwrap().cell_center(1, 1).unwrap();
        let mut item = motion_fixture();
        item.payload["location"] = serde_json::to_value(location).unwrap();
        envelopes.push(item.clone());
        let view = Projected::from_envelopes(&envelopes);
        let camera = crate::scene::fitted_camera(&view, Rect::new(0.0, 0.0, 800.0, 600.0), 1.0)
            .unwrap()
            .unwrap();
        let transform = crate::scene::map_projection(&view, Some(&camera)).unwrap();
        let point = transform.project_point(&location);
        assert_eq!(
            crate::scene::motion_at(&view, Some(&camera), point),
            Some(item.product_id.clone())
        );
        let resized = camera
            .resized_preserving_target(Rect::new(40.0, 20.0, 1100.0, 700.0), 1.5)
            .unwrap();
        let moved = crate::scene::map_projection(&view, Some(&resized))
            .unwrap()
            .project_point(&location);
        assert_ne!(point, moved);
        assert_eq!(
            crate::scene::motion_at(&view, Some(&resized), moved),
            Some(item.product_id.clone())
        );
        assert!(crate::scene::motion_at(&view, Some(&camera), Point::new(-1.0, -1.0)).is_none());
        let typed = view.station_motion().first().unwrap();
        let mut scene = eew_viz::raster::Scene::new(800, 600, eew_viz::tokens::neutral::CANVAS);
        crate::motion_ui::push_marker(&mut scene, &transform, typed, true);
        assert!(scene.commands().iter().any(|command| matches!(command, Command::Disc { centre, radius, .. } if *centre == point && *radius == 10.5)));
        let text = motion_selection_text(&view, &item.product_id);
        for expected in [
            "motion.1",
            "pga",
            "0.000000e0 m/s^2",
            "conversion_warmup",
            "unknown calibrated uncertainty",
            "source independent",
            "source-clock accuracy",
            "independent tracks",
        ] {
            assert!(text.contains(expected), "{expected}: {text}");
        }
        assert!(!text.contains("sigma ln 0"));
        assert_eq!(
            view.station_motion()[0].payload.inputs[0].metadata_epoch_sha256,
            "b".repeat(64)
        );
        // No fallback to other observation or current receiver-health positions.
        envelopes.last_mut().unwrap().payload["location"] = serde_json::Value::Null;
        let unlocated = Projected::from_envelopes(&envelopes);
        assert!(crate::scene::motion_at(&unlocated, Some(&camera), point).is_none());
        assert!(
            crate::motion_ui::accessibility_text(&unlocated, None)
                .contains("1 motion windows without a position")
        );
        assert!(
            motion_selection_text(&unlocated, &item.product_id).contains("position unavailable")
        );
        assert_eq!(
            envelopes.last().unwrap().payload["pga"],
            item.payload["pga"]
        );
    }

    #[test]
    fn motion_only_map_uses_original_points_and_camera_controls_without_a_field_grid() {
        use eew_viz::{
            camera::FollowMode, keymap::Action, layers::LayerSet, layout::Rect, ramp::Measure,
            raster::Command,
        };
        let mut item = motion_fixture();
        let location = eew_products::geometry::GeoPoint::new(35.0, -118.0, 0.0).unwrap();
        item.payload["location"] = serde_json::to_value(location).unwrap();
        let view = Projected::from_envelopes(std::slice::from_ref(&item));
        assert!(
            view.grid().is_none() && view.motions().is_empty() && view.arrival_fields().is_empty()
        );
        let viewport = Rect::new(0.0, 0.0, 800.0, 600.0);
        let mut camera = crate::scene::fitted_camera(&view, viewport, 1.0)
            .unwrap()
            .unwrap();
        let bounds = crate::scene::map_bounds(&view).unwrap().unwrap();
        let transform = crate::scene::map_projection(&view, Some(&camera)).unwrap();
        let point = transform.project_point(&location);
        assert_eq!(
            crate::scene::motion_at(&view, Some(&camera), point),
            Some(item.product_id.clone())
        );
        assert!(
            crate::scene::inspect(
                &view,
                Some(&camera),
                None,
                &crate::scene::Focus {
                    point,
                    hold: eew_viz::inspect::Hold::Pinned
                },
                Measure::Pga
            )
            .is_none()
        );
        let layers = LayerSet::default();
        let rendered = crate::scene::build_layers(
            &view,
            Some(&camera),
            viewport,
            None,
            crate::scene::SceneOptions {
                cell_edges: true,
                measure: Measure::Pga,
                layers: &layers,
                pinned: None,
                show_sites: true,
                selected_site_id: None,
                selected_motion_id: Some(item.product_id.as_str()),
            },
        );
        assert!(
            !rendered.surface().commands().is_empty(),
            "graticule without an invented grid"
        );
        assert!(
            rendered
                .surface()
                .commands()
                .iter()
                .all(|c| matches!(c, Command::Polyline { .. }))
        );
        assert!(
            rendered
                .marks()
                .commands()
                .iter()
                .any(|c| matches!(c, Command::Disc { centre, .. } if *centre == point))
        );
        assert!(
            rendered
                .marks()
                .commands()
                .iter()
                .any(|c| matches!(c, Command::Polyline { .. })),
            "scale bar"
        );
        let text = crate::scene::camera_status_text_with_context(&view, Some(&camera), None, false);
        assert!(
            text.contains("padded original motion positions; no field or spatial support inferred")
        );
        assert!(text.contains("no basemap"));
        let mut controller = crate::map_interaction::Controller::default();
        for action in [Action::MapPanWest, Action::MapZoomIn] {
            controller
                .apply(
                    &mut camera,
                    bounds,
                    crate::map_interaction::command_for_action(action, viewport).unwrap(),
                )
                .unwrap();
            assert_eq!(camera.follow_mode(), FollowMode::None);
        }
        let moved = crate::scene::map_projection(&view, Some(&camera))
            .unwrap()
            .project_point(&location);
        assert_ne!(point, moved);
        assert_eq!(
            crate::scene::motion_at(&view, Some(&camera), moved),
            Some(item.product_id.clone())
        );
        controller
            .apply(
                &mut camera,
                bounds,
                crate::map_interaction::MapCommand::FitAll,
            )
            .unwrap();
        assert_eq!(camera.follow_mode(), FollowMode::AllProducts);
        assert_eq!(camera.fitted_bounds(), bounds);
        assert_eq!(
            crate::scene::map_projection(&view, Some(&camera))
                .unwrap()
                .project_point(&location),
            point
        );
        assert_eq!(view.station_motion()[0].payload.location, Some(location));
        assert!(
            view.grid().is_none(),
            "display geometry never becomes a scientific grid"
        );
        assert_eq!(view.station_motion()[0].payload.pga.sigma_ln, None);
    }

    #[test]
    fn motion_only_extents_refuse_unsupported_geography_and_disappear_at_original_lease() {
        use eew_viz::{camera::CameraError, layout::Rect};
        let positioned = |latitude, longitude| {
            let mut item = live_motion_fixture();
            item.payload["location"] = serde_json::to_value(
                eew_products::geometry::GeoPoint::new(latitude, longitude, 0.0).unwrap(),
            )
            .unwrap();
            item
        };
        let at_edge = positioned(85.0, 180.0);
        let view = Projected::from_envelopes(std::slice::from_ref(&at_edge));
        let bounds = crate::scene::map_bounds(&view).unwrap().unwrap();
        assert_eq!(bounds.north_deg(), 85.0);
        assert_eq!(bounds.east_deg(), 180.0);
        assert!(bounds.south_deg() < 85.0 && bounds.west_deg() < 180.0);
        let unsupported = Projected::from_envelopes(&[positioned(86.0, 0.0)]);
        assert_eq!(
            crate::scene::map_bounds(&unsupported),
            Err(CameraError::HighLatitudeUnsupported)
        );
        assert_eq!(
            unsupported.station_motion().len(),
            1,
            "still inspectable as an original window"
        );
        let mut second = positioned(35.0, -179.0);
        second.product_id = id("motion.2");
        second.payload["observation_id"] = serde_json::json!(second.product_id.as_str());
        let wide = Projected::from_envelopes(&[positioned(35.0, 179.0), second.clone()]);
        assert_eq!(
            crate::scene::map_bounds(&wide),
            Err(CameraError::AntimeridianUnsupported)
        );
        second.payload["location"] =
            serde_json::to_value(eew_products::geometry::GeoPoint::new(35.0, -117.0, 0.0).unwrap())
                .unwrap();
        let item = positioned(35.0, -118.0);
        let collinear = Projected::from_envelopes(&[item.clone(), second]);
        let bounds = crate::scene::map_bounds(&collinear).unwrap().unwrap();
        assert!(bounds.south_deg() < 35.0 && bounds.north_deg() > 35.0);
        assert!(bounds.west_deg() < -118.0 && bounds.east_deg() > -117.0);
        // An existing field retains its exact original extent and cell reader.
        let mut native = super::bundled_envelopes_for_tests(eew_backend::DURATION_NS);
        let original = Projected::from_envelopes(&native);
        native.push(at_edge);
        let with_point = Projected::from_envelopes(&native);
        assert_eq!(
            crate::scene::map_bounds(&with_point).unwrap().unwrap(),
            eew_viz::camera::GeographicBounds::from_grid(original.grid().unwrap()).unwrap()
        );
        let received = std::time::Instant::now();
        let backend = crate::client::BackendView {
            mode: Some(eew_protocol::BackendMode::LiveShadow),
            connection: crate::client::Connection::Compatible,
            products: vec![item.clone()].into(),
            latest_publication_monotonic: Some(eew_domain::MonotonicTimestamp::from_nanos(
                1_000_000_000,
            )),
            publication_received_at: received,
            ..Default::default()
        };
        let current = Projected::from_backend(&backend, received);
        let viewport = Rect::new(0.0, 0.0, 800.0, 600.0);
        let camera = crate::scene::fitted_camera(&current, viewport, 1.0).unwrap();
        assert!(camera.is_some());
        let expired =
            Projected::from_backend(&backend, received + std::time::Duration::from_secs(30));
        assert!(crate::scene::map_bounds(&expired).unwrap().is_none());
        assert!(crate::scene::map_projection(&expired, camera.as_ref()).is_none());
        assert_eq!(backend.products.as_ref(), vec![item].as_slice());
        assert_eq!(expired.display_withheld_count(), 1);
    }

    #[test]
    fn motion_v2_keeps_observed_zero_unknown_uncertainty_and_refuses_invalid_or_unknown_payloads() {
        let item = motion_fixture();
        let view = Projected::from_envelopes(std::slice::from_ref(&item));
        assert_eq!(view.station_motion().len(), 1);
        assert!(view.stations().is_empty());
        assert_eq!(view.station_motion()[0].payload.pga.sigma_ln, None);
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        crate::apply_theme(&ctx);
        ctx.enable_accesskit();
        let mut readable = String::new();
        for _ in 0..2 {
            let output = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.set_min_size(egui::vec2(1200.0, 800.0));
                    let _selection = crate::views::stations(ui, &view, 0.0, None, None);
                });
            });
            if let Some(tree) = output.platform_output.accesskit_update {
                readable = tree
                    .nodes
                    .iter()
                    .flat_map(|(_, node)| [node.label(), node.value()])
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .to_lowercase();
            }
        }
        assert!(readable.contains("observed station pga / pgv"));
        assert!(readable.contains("pga 0.000000e0 m/s^2"));
        assert!(readable.contains("conversion_warmup"));
        assert!(readable.contains("unknown calibrated uncertainty"));
        assert_eq!(
            view.station_motion()[0]
                .payload
                .pga
                .peaks
                .as_ref()
                .expect("observed zero")
                .z_up,
            0.0
        );
        let mut bad = item.clone();
        bad.payload["pga"]["peaks"]["north"] = serde_json::json!(-1.0);
        assert!(
            Projected::from_envelopes(&[bad])
                .station_motion()
                .is_empty()
        );
        let mut bad_identity = item.clone();
        bad_identity.payload["inputs"][0]["response_sha256"] = serde_json::json!("missing");
        assert!(
            Projected::from_envelopes(&[bad_identity])
                .station_motion()
                .is_empty()
        );
        let mut duplicate = item.clone();
        duplicate.payload["inputs"][1] = duplicate.payload["inputs"][0].clone();
        assert!(
            Projected::from_envelopes(&[duplicate])
                .station_motion()
                .is_empty()
        );
        let mut unknown = item.clone();
        unknown.payload_schema_version = "eew.product.station-observation/99".to_owned();
        assert!(
            Projected::from_envelopes(&[unknown])
                .station_motion()
                .is_empty()
        );
        let mut expired = item;
        expired.lifecycle = Lifecycle::Expired;
        expired.status_reason = Some("modeled lease expired".to_owned());
        let view = Projected::from_envelopes(&[expired]);
        assert!(view.station_motion().is_empty());
        assert_eq!(view.ledger[0].lifecycle, Lifecycle::Expired);
    }

    #[test]
    fn station_mmi_is_accessible_separate_and_rejects_false_uncertainty_and_stale_values() {
        use eew_products::{
            ground_motion_v2::StationMotionObservation,
            station_intensity::{STATION_MMI_SCHEMA, StationMmiObservation},
        };
        let mut parent = motion_fixture();
        parent.payload["pga"]["peaks"] = serde_json::json!({"z_up":10.0,"north":0.5,"east":1.0,"horizontal_vector":1.118033988749895,"three_component_vector":10.062305898749054});
        let motion: StationMotionObservation =
            serde_json::from_value(parent.payload.clone()).unwrap();
        let value = StationMmiObservation::from_motion(
            "mmi.1".to_owned(),
            motion,
            1,
            "f".repeat(64),
            eew_products::intensity::WORDEN_BILINEAR_COEFFICIENT_BITS_SHA256.to_owned(),
        )
        .unwrap();
        let mut item = envelope(
            "mmi.1",
            ProductKind::StationGroundMotion,
            Lifecycle::Active,
            serde_json::to_value(&value).unwrap(),
        );
        item.payload_schema_version = STATION_MMI_SCHEMA.to_owned();
        let projected = Projected::from_envelopes(&[parent, item.clone()]);
        assert_eq!(projected.station_motion().len(), 1);
        assert_eq!(projected.station_mmi().len(), 1);
        assert!(projected.motions().is_empty());
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        crate::apply_theme(&ctx);
        ctx.enable_accesskit();
        let mut text = String::new();
        for _ in 0..2 {
            let output = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.set_min_size(egui::vec2(1800.0, 4000.0));
                    let _selection = crate::views::stations(ui, &projected, 0.0, None, None);
                });
            });
            if let Some(tree) = output.platform_output.accesskit_update {
                text = tree
                    .nodes
                    .iter()
                    .flat_map(|(_, node)| [node.label(), node.value()])
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .to_lowercase();
            }
        }
        for expected in [
            "development station mmi",
            "published conversion scatter",
            "relation only",
            "total uncertainty",
            "conversion_warmup",
            "not finalized jma",
            "maximum_of_absolute_canonical_north_and_east_peaks",
        ] {
            assert!(text.contains(expected), "{expected}: {text}");
        }
        let mut quiet_motion = value.input_motion.clone();
        let peaks = quiet_motion.pga.peaks.as_mut().unwrap();
        for peak in [
            &mut peaks.z_up,
            &mut peaks.north,
            &mut peaks.east,
            &mut peaks.horizontal_vector,
            &mut peaks.three_component_vector,
        ] {
            *peak *= 1e-6;
        }
        let quiet = StationMmiObservation::from_motion(
            value.observation_id.clone(),
            quiet_motion,
            value.input_motion_revision,
            value.input_motion_payload_sha256.clone(),
            value.model_coefficient_bits_sha256.clone(),
        )
        .unwrap();
        let mut quiet_item = item.clone();
        quiet_item.payload = serde_json::to_value(quiet).unwrap();
        let quiet_view = Projected::from_envelopes(&[quiet_item]);
        let quiet_text = crate::a11y::tree_of(|ui| {
            ui.set_min_size(egui::vec2(1800.0, 4000.0));
            ui.set_clip_rect(egui::Rect::from_min_size(
                ui.min_rect().min,
                egui::vec2(1800.0, 4000.0),
            ));
            let _selection = crate::views::stations(ui, &quiet_view, 0.0, None, None);
        })
        .nodes
        .iter()
        .flat_map(|(_, node)| [node.label(), node.value()])
        .flatten()
        .collect::<Vec<_>>()
        .join(" ");
        assert!(quiet_text.contains("MMI from PGA 1.00 (relation clamp)"));
        assert!(quiet_text.contains(&value.qualification), "{quiet_text}");
        assert!(!quiet_text.contains("No station reported in this run."));
        for (pointer, new_value) in [
            ("/scale", serde_json::json!("JMA")),
            ("/pga/total_sigma_mmi", serde_json::json!(0.66)),
            ("/pga/estimate/value", serde_json::json!(9.0)),
        ] {
            let mut corrupt = item.clone();
            *corrupt.payload.pointer_mut(pointer).unwrap() = new_value;
            let rejected = Projected::from_envelopes(&[corrupt]);
            assert!(rejected.station_mmi().is_empty());
            assert!(rejected.ledger[0].decode_failed);
        }
        item.lifecycle = Lifecycle::Expired;
        item.status_reason = Some("lease expired".to_owned());
        let expired = Projected::from_envelopes(&[item]);
        assert!(expired.station_mmi().is_empty());
        assert_eq!(expired.ledger[0].lifecycle, Lifecycle::Expired);
    }

    #[test]
    fn live_source_magnitude_inherits_exact_current_source_and_reports_unqualified_age()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::client::{BackendView, Connection};
        use eew_products::{
            geometry::{GeoPoint, slant_distance_km},
            local_magnitude::{
                LOCAL_MAGNITUDE_COEFFICIENT_SHA256, LOCAL_MAGNITUDE_ID, LocalMagnitudeStation,
                MINIMUM_MAGNITUDE_STATIONS, MagnitudeWaveformReference, QUALIFICATION,
                SOURCE_MAGNITUDE_SCHEMA, SourceMagnitudeObservation, WAVEFORM_MODEL_ID,
                WAVEFORM_MODEL_SHA256,
            },
            source::MagnitudeEstimate,
            source_v2::SourceRevisionV2,
        };
        use eew_protocol::{BackendMode, LineageKind, LineageReference};
        use sha2::{Digest, Sha256};
        use std::time::{Duration, Instant};

        let parent = live_development_source("event.test.source");
        let source: SourceRevisionV2 = serde_json::from_value(parent.payload.clone())?;
        let mut motion = motion_fixture();
        // Use a positive availability offset to reproduce the old live clamp.
        motion.payload["session_start_utc"] =
            serde_json::json!(motion.created_utc.unix_nanos() - 1_000_000_000);
        let motion_payload_sha256 =
            format!("{:x}", Sha256::digest(serde_json::to_vec(&motion.payload)?));
        let receiver = GeoPoint::new(34.5, -118.0, 0.0)?;
        let hypocenter = *source.geometry.hypocenter().ok_or("source location")?;
        let local = SourceMagnitudeObservation {
            schema_version: SOURCE_MAGNITUDE_SCHEMA.to_owned(),
            product_id: format!("{}.magnitude", parent.product_id),
            source_product_id: parent.product_id.to_string(),
            source_revision: source.revision,
            available_at_unix_nanos: parent.created_utc.unix_nanos(),
            model_id: LOCAL_MAGNITUDE_ID.to_owned(),
            model_coefficient_bits_sha256: LOCAL_MAGNITUDE_COEFFICIENT_SHA256.to_owned(),
            waveform_model_id: WAVEFORM_MODEL_ID.to_owned(),
            waveform_model_sha256: WAVEFORM_MODEL_SHA256.to_owned(),
            source_hypocenter: Some(hypocenter),
            stations: vec![LocalMagnitudeStation {
                station_id: "test.station".to_owned(),
                instrument_group_sha256: None,
                receiver,
                hypocentral_distance_km: slant_distance_km(&hypocenter, &receiver),
                conditional_p_unix_nanos: motion.created_utc.unix_nanos(),
                signal_start_unix_nanos: None,
                signal_end_exclusive_unix_nanos: None,
                north_peak_mm: None,
                east_peak_mm: None,
                north_ml: None,
                east_ml: None,
                station_ml: None,
                valid_samples: 0,
                clipped: None,
                unavailable_reason: Some("authored unsupported waveform window".to_owned()),
                inputs: vec![MagnitudeWaveformReference {
                    motion: serde_json::from_value(motion.payload)?,
                    motion_product_id: motion.product_id.to_string(),
                    motion_revision: motion.revision.get(),
                    motion_payload_sha256,
                    waveform_values_sha256: "a".repeat(64),
                    coefficient_bits_sha256: None,
                    available_at_unix_nanos: motion.created_utc.unix_nanos(),
                }],
            }],
            minimum_stations: MINIMUM_MAGNITUDE_STATIONS,
            estimate: MagnitudeEstimate::Unavailable,
            total_sigma: None,
            first_assigned_p_onset_unix_nanos: None,
            unavailable_reason: Some("insufficient stations".to_owned()),
            qualification: QUALIFICATION.to_owned(),
            experimental: true,
            warning_capability: false,
        };
        local.validate()?;
        let mut child = envelope(
            &local.product_id,
            ProductKind::SourceRevision,
            Lifecycle::Active,
            serde_json::to_value(&local)?,
        );
        child.payload_schema_version = SOURCE_MAGNITUDE_SCHEMA.to_owned();
        child.expiry_utc = parent.expiry_utc;
        child.lineage = vec![LineageReference {
            kind: LineageKind::Product,
            id: id(&format!("{}:{}", parent.product_id, parent.revision)),
            sha256: Some(Sha256Hex::parse(&format!(
                "{:x}",
                Sha256::digest(serde_json::to_vec(&parent.payload)?)
            ))?),
        }];
        let received = Instant::now();
        let mut backend = BackendView {
            mode: Some(BackendMode::LiveShadow),
            connection: Connection::Compatible,
            products: vec![parent.clone(), child.clone()].into(),
            latest_publication_monotonic: Some(MonotonicTimestamp::from_nanos(10)),
            publication_received_at: received,
            ..Default::default()
        };
        let text = |projected: &Projected, clock| {
            crate::a11y::tree_of(|ui| {
                ui.set_min_size(egui::vec2(1800.0, 4000.0));
                ui.set_clip_rect(egui::Rect::from_min_size(
                    ui.min_rect().min,
                    egui::vec2(1800.0, 4000.0),
                ));
                crate::views::products(
                    ui,
                    projected,
                    clock,
                    eew_viz::ramp::Measure::Pga,
                    &eew_viz::layers::LayerSet::default(),
                );
            })
            .nodes
            .iter()
            .flat_map(|(_, node)| [node.label(), node.value()])
            .flatten()
            .collect::<Vec<_>>()
            .join(" ")
        };
        let current = Projected::from_backend(&backend, received);
        assert_eq!(current.source_magnitudes()[0].payload, local);
        let live = text(&current, 0.0);
        assert!(
            live.contains("Input availability age")
                && live.contains("Unqualified host/source clocks"),
            "{live}"
        );

        let withheld = |backend: &BackendView, at| {
            let projected = Projected::from_backend(backend, at);
            assert!(projected.source_magnitudes().is_empty());
            let held = projected
                .ledger
                .iter()
                .find(|row| row.product_id == child.product_id)
                .unwrap();
            assert!(!held.drawn && !held.decode_failed);
            assert!(
                held.display_withheld_reason
                    .as_deref()
                    .unwrap()
                    .contains("exact current source")
            );
        };
        withheld(&backend, received + Duration::from_secs(11));
        assert_eq!(backend.products.as_ref(), &[parent.clone(), child.clone()]);
        backend.connection = Connection::Disconnected { since: received };
        withheld(&backend, received);
        backend.connection = Connection::Compatible;
        let mut replaced = parent.clone();
        replaced.revision = Revision::new(2)?;
        replaced.payload["revision"] = serde_json::json!(2);
        replaced.payload["supersedes_revision"] = serde_json::json!(1);
        backend.products = vec![replaced, child.clone()].into();
        withheld(&backend, received);
        let mut altered = parent;
        altered.payload["qualification"] =
            serde_json::json!("A different body at the same revision");
        backend.products = vec![altered, child.clone()].into();
        withheld(&backend, received);
        backend.products = vec![child.clone()].into();
        withheld(&backend, received);

        backend.mode = Some(BackendMode::ArchiveReplay);
        let archived = Projected::from_backend(&backend, received);
        assert_eq!(archived.source_magnitudes()[0].payload, local);
        let history = text(&archived, 2.0);
        assert!(
            history.contains("Input availability age")
                && history.contains("1.0 s")
                && !history.contains("Unqualified host/source clocks"),
            "{history}"
        );
        Ok(())
    }

    #[test]
    #[ignore = "requires supplied actual backend magnitude envelopes; no acquisition"]
    fn actual_source_magnitude_is_accessible_and_rejects_false_precision() {
        let bytes =
            std::fs::read(std::env::var("EEW_LOCAL_MAGNITUDE_CLIENT_INPUT").unwrap()).unwrap();
        let products: Vec<ProductEnvelope> = serde_json::from_slice(&bytes).unwrap();
        let mut item = products
            .into_iter()
            .find(|p| p.payload["estimate"]["value"].as_f64().is_some())
            .expect("actual available magnitude");
        let projected = Projected::from_envelopes(std::slice::from_ref(&item));
        assert_eq!(projected.source_magnitudes().len(), 1);
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        crate::apply_theme(&ctx);
        ctx.enable_accesskit();
        let mut text = String::new();
        for _ in 0..2 {
            let output = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.set_min_size(egui::vec2(1800.0, 8000.0));
                    crate::views::products(
                        ui,
                        &projected,
                        0.0,
                        eew_viz::ramp::Measure::Pga,
                        &eew_viz::layers::LayerSet::default(),
                    );
                });
            });
            if let Some(tree) = output.platform_output.accesskit_update {
                text = tree
                    .nodes
                    .iter()
                    .flat_map(|(_, n)| [n.label(), n.value()])
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .to_lowercase();
            }
        }
        for expected in [
            "provisional local magnitude",
            "ml_hutton_boore1987_development",
            "total uncertainty",
            "unknown",
            "hypocentral distance",
            "correlated evidence",
            "source clock accuracy",
            "frequency-dependent phase delay",
        ] {
            assert!(text.contains(expected), "missing {expected}");
        }
        for (pointer, new_value) in [
            ("/total_sigma", serde_json::json!(0.1)),
            ("/estimate/value", serde_json::json!(99.0)),
            ("/waveform_model_sha256", serde_json::json!("0".repeat(64))),
        ] {
            let mut corrupt = item.clone();
            *corrupt.payload.pointer_mut(pointer).unwrap() = new_value;
            let rejected = Projected::from_envelopes(&[corrupt]);
            assert!(rejected.source_magnitudes().is_empty());
            assert!(rejected.ledger[0].decode_failed);
        }
        item.lifecycle = Lifecycle::Expired;
        item.status_reason = Some("lease expired".to_owned());
        assert!(
            Projected::from_envelopes(&[item])
                .source_magnitudes()
                .is_empty()
        );
    }

    /// The same envelope with a chosen revision and producing component.
    fn revised(
        product_id: &str,
        kind: ProductKind,
        lifecycle: Lifecycle,
        revision: u64,
        producer: &str,
    ) -> ProductEnvelope {
        let mut envelope = envelope(product_id, kind, lifecycle, serde_json::json!({}));
        envelope.revision = Revision::new(revision).expect("positive revision");
        envelope.producer.component = producer.to_owned();
        envelope
    }

    fn station(id_text: &str) -> serde_json::Value {
        serde_json::json!({
            "observation_id": format!("obs-{id_text}"),
            "station_id": id_text,
            "location": { "latitude_deg": 35.9, "longitude_deg": -117.7, "depth_km": 0.0 },
            "measure": "PGA",
            "units": "cm/s^2",
            "component": "geometric_mean_horizontal",
            "value": 12.5,
            "sigma_ln": 0.35,
            "causality": "causal",
            "data_age_s": 1.2,
            "clipped": false,
            "quality": "ok"
        })
    }

    fn detection_candidate() -> DetectionCandidate {
        let origin =
            UtcTimestamp::from_unix_nanos(1_786_672_800_000_000_000).expect("valid fixture time");
        let timing = station_timing(origin);
        DetectionCandidate {
            schema_version: DETECTION_CANDIDATE_SCHEMA.to_owned(),
            candidate_id: "candidate.console".to_owned(),
            stream: StreamIdentity {
                canonical_source: "FDSN:XF_TEST_00_H_H_Z".to_owned(),
                network: "XF".to_owned(),
                station: "TEST".to_owned(),
                provider: "fixture".to_owned(),
                metadata_epoch: "epoch.fixture".to_owned(),
                component: None,
                contributing_sources: vec![
                    "FDSN:XF_TEST_00_H_H_Z".to_owned(),
                    "FDSN:XF_TEST_00_H_H_N".to_owned(),
                    "FDSN:XF_TEST_00_H_H_E".to_owned(),
                ],
            },
            detector: DetectorIdentity {
                detector: "recursive-sta-lta".to_owned(),
                detector_version: "eew-detect/recursive-sta-lta/1".to_owned(),
                configuration_sha256: "a".repeat(64),
                threshold_version: "unselected/1".to_owned(),
                threshold_basis: Some(ThresholdBasis::Unselected),
            },
            first_sample_utc: origin,
            latest_sample_utc: origin,
            created_at_utc: origin,
            created_at_monotonic: MonotonicTimestamp::from_nanos(0),
            first_crossing_utc: origin,
            characteristic_value: 5.0,
            threshold: 4.0,
            peak_characteristic_value: 6.0,
            eligibility: Eligibility::Eligible,
            eligibility_reasons: Vec::new(),
            condition: InputCondition::default(),
            lineage: InputLineage {
                pipeline_identity: "eew-core/causal-detector-input-pipeline/1".to_owned(),
                unit: "M/S".to_owned(),
                response_corrected: true,
                sample_rate_hz: 50.0,
                canonical_orientation: true,
                reset_reasons: vec!["first_frame".to_owned()],
                source_reference: None,
            },
            latency: CandidateLatency {
                observation_wait_nanos: Some(0),
                preprocessing_nanos: Some(0),
                queue_nanos: Some(0),
                compute_nanos: Some(0),
            },
            timing: Some(timing),
            declares_event: false,
            experimental: true,
            warning_capability: false,
        }
    }

    fn phase_pick() -> PhasePick {
        let origin =
            UtcTimestamp::from_unix_nanos(1_786_672_800_000_000_000).expect("valid fixture time");
        PhasePick {
            schema_version: PHASE_PICK_SCHEMA.to_owned(),
            pick_id: "pick.console".to_owned(),
            candidate_id: "candidate.console".to_owned(),
            picker: PickerIdentity {
                algorithm: "three-component-p".to_owned(),
                algorithm_version: "eew-detect/three-component-p/1".to_owned(),
                model_id: None,
                training_provenance: None,
                matching_version: "unselected/1".to_owned(),
                debounce_version: "unselected/1".to_owned(),
                threshold_version: "unselected/1".to_owned(),
                threshold_basis: Some(ThresholdBasis::Unselected),
                refiner: Some(RefinerIdentity {
                    algorithm: "aic-maeda".to_owned(),
                    algorithm_version: "eew-detect/aic-maeda/1".to_owned(),
                    configuration_version: "unselected/1".to_owned(),
                    threshold_basis: Some(ThresholdBasis::Unselected),
                }),
            },
            family: PhaseFamily::P,
            detailed_phase: None,
            onset_utc: origin,
            uncertainty: OnsetUncertainty::Categorical {
                quality: OnsetQuality::Impulsive,
            },
            confidence: PickConfidence {
                score: 0.0,
                calibration_version: None,
            },
            polarity: Polarity::Undetermined,
            evidence: ComponentEvidence {
                vertical_available: true,
                horizontal_available: true,
                polarization_used: true,
                amplitude_evolution_used: true,
            },
            state: PickState::Refined,
            state_reason: None,
            refinement_wait_nanos: Some(500_000_000),
            timing: Some(PickProcessingTiming::new(
                station_timing(origin),
                DurationNanos::from_nanos(500_000_000),
            )),
            experimental: true,
            warning_capability: false,
        }
    }

    fn station_timing(origin: UtcTimestamp) -> StationProcessingTiming {
        StationProcessingTiming::from_boundaries(
            StationUtcBoundaries {
                preprocessing_started_at: origin,
                preprocessing_completed_at: origin,
                product_created_at: origin,
            },
            StationMonotonicBoundaries {
                first_observed_at: MonotonicTimestamp::from_nanos(0),
                preprocessing_started_at: MonotonicTimestamp::from_nanos(0),
                preprocessing_completed_at: MonotonicTimestamp::from_nanos(0),
                adapter_started_at: MonotonicTimestamp::from_nanos(0),
                product_created_at: MonotonicTimestamp::from_nanos(0),
            },
        )
        .expect("coherent fixture timing")
    }

    fn detection_envelope(product_id: &str) -> ProductEnvelope {
        let candidate = detection_candidate();
        let mut envelope = envelope(
            product_id,
            ProductKind::DetectionObservation,
            Lifecycle::Active,
            serde_json::to_value(&candidate).expect("serializable candidate"),
        );
        envelope.payload_schema_version = candidate.schema_version;
        envelope
    }

    fn pick_envelope(product_id: &str) -> ProductEnvelope {
        let pick = phase_pick();
        let mut envelope = envelope(
            product_id,
            ProductKind::PhasePick,
            Lifecycle::Active,
            serde_json::to_value(&pick).expect("serializable pick"),
        );
        envelope.payload_schema_version = pick.schema_version;
        envelope
    }

    fn monitored_site(site_id: &str, revision: u64) -> MonitoredSite {
        let created = ProtocolTimestamp::parse("2026-08-24T12:00:00Z").expect("valid");
        let updated = ProtocolTimestamp::parse("2026-08-24T12:01:00Z").expect("valid");
        MonitoredSite {
            schema_version: MONITORED_SITE_STATE_SCHEMA.to_owned(),
            site_id: id(site_id),
            revision: Revision::new(revision).expect("positive revision"),
            label: format!("Private {site_id}"),
            latitude_degrees: 35.25,
            longitude_degrees: -117.75,
            elevation_metres: Some(810.0),
            horizontal_uncertainty_metres: 25.0,
            location_source: LocationSource::MapClick,
            location_provider: None,
            acquired_utc: created,
            persistence: SitePersistencePolicy::SessionOnly,
            privacy: SitePrivacyPolicy::PrivateLocalExact,
            active: true,
            local_decision_profile_id: None,
            created_utc: created,
            updated_utc: updated,
        }
    }

    fn site_envelope(site_id: &str, revision: u64) -> ProductEnvelope {
        let site = monitored_site(site_id, revision);
        let mut envelope = envelope(
            &format!("site-state/{site_id}"),
            ProductKind::MonitoredSiteState,
            Lifecycle::Active,
            serde_json::to_value(&site).expect("serializable site"),
        );
        envelope.payload_schema_version = MONITORED_SITE_STATE_SCHEMA.to_owned();
        envelope.revision = site.revision;
        envelope
    }

    fn impact_envelope(site_id: &str, revision: u64) -> ProductEnvelope {
        let product_id = format!("site-impact/{site_id}");
        let impact = SiteImpactUnavailable {
            schema_version: SITE_IMPACT_UNAVAILABLE_SCHEMA.to_owned(),
            product_id: product_id.clone(),
            site_id: site_id.to_owned(),
            site_revision: revision,
            reason: SiteImpactUnavailableReason::NoAuthoritativeSiteImpactProducer,
            location_uncertainty_handling:
                LocationUncertaintyHandling::NotEvaluatedBecauseImpactUnavailable,
            qualification: CLAIM_BOUNDARY.to_owned(),
        };
        let mut envelope = envelope(
            &product_id,
            ProductKind::SiteImpact,
            Lifecycle::Active,
            serde_json::to_value(impact).expect("serializable impact"),
        );
        envelope.payload_schema_version = SITE_IMPACT_UNAVAILABLE_SCHEMA.to_owned();
        envelope.revision = Revision::new(revision).expect("positive revision");
        envelope
    }

    #[test]
    fn nothing_arrives_and_nothing_is_drawn() {
        let projected = Projected::from_envelopes(&[]);
        assert!(projected.stations().is_empty());
        assert!(projected.dominant().is_none());
        // The console draws an empty map. It does not build one.
        assert!(projected.grid().is_none());
    }

    #[test]
    fn a_cancelled_product_is_not_drawn() {
        let projected = Projected::from_envelopes(&[
            envelope(
                "station.live",
                ProductKind::StationGroundMotion,
                Lifecycle::Active,
                station("SYN01"),
            ),
            envelope(
                "station.gone",
                ProductKind::StationGroundMotion,
                Lifecycle::Cancelled,
                station("SYN02"),
            ),
        ]);
        // Withdrawn is not the same as never sent, and the reducer keeps both.
        // What must not happen is drawing the withdrawn one as though it were
        // still reporting.
        assert_eq!(projected.stations().len(), 1);
        assert_eq!(projected.stations()[0].station_id, "SYN01");
    }

    #[test]
    fn an_undecodable_payload_is_counted_not_invented() {
        let projected = Projected::from_envelopes(&[envelope(
            "station.broken",
            ProductKind::StationGroundMotion,
            Lifecycle::Active,
            serde_json::json!({ "station_id": "SYN01" }),
        )]);
        assert!(projected.stations().is_empty());
        // Counted, so a console drawing less than it was sent can say so
        // rather than looking like a backend that sent less.
        assert_eq!(projected.undecodable_count(), 1);
    }

    #[test]
    fn stations_are_drawn_in_a_stable_order() {
        let projected = Projected::from_envelopes(&[
            envelope(
                "station.2",
                ProductKind::StationGroundMotion,
                Lifecycle::Active,
                station("SYN09"),
            ),
            envelope(
                "station.1",
                ProductKind::StationGroundMotion,
                Lifecycle::Active,
                station("SYN01"),
            ),
        ]);
        // Sorted by station, not by arrival: a map that reordered itself
        // because a delta came in a different sequence would flicker for no
        // scientific reason.
        let order: Vec<&str> = projected
            .stations()
            .iter()
            .map(|station| station.station_id.as_str())
            .collect();
        assert_eq!(order, ["SYN01", "SYN09"]);
    }

    #[test]
    fn status_products_are_carried_without_being_drawn() {
        let projected = Projected::from_envelopes(&[envelope(
            "service.health",
            ProductKind::ServiceHealth,
            Lifecycle::Active,
            serde_json::json!({ "state": "serving" }),
        )]);
        // Service health is status, not geography. It is not undecodable, and
        // it is not on the map.
        assert_eq!(projected.undecodable_count(), 0);
        assert!(projected.grid().is_none());
    }

    // Campaign section 9.1: the client accepts the full product set with fixture
    // streams exercising revision, cancellation, disagreement, and expiry.
    // Most cannot be produced yet; sites and explicit unavailable impact can.
    // What is under test is that every kind is held and described rather than
    // dropped.

    #[test]
    fn every_product_kind_is_accepted_and_accounted_for() {
        // FeedHealth is deliberately absent: campaign section 9.2 gave it a
        // typed view, so it is drawn rather than merely held.
        let kinds = [
            ProductKind::ServiceHealth,
            ProductKind::StationState,
            ProductKind::ChannelState,
            ProductKind::DetectionObservation,
            ProductKind::PhasePick,
            ProductKind::EventHypothesis,
            ProductKind::IntensityGrid,
            ProductKind::MonitoredSiteState,
            ProductKind::SiteImpact,
            ProductKind::ExperimentalDecision,
            ProductKind::DiagnosticEvent,
        ];
        let envelopes: Vec<_> = kinds
            .iter()
            .enumerate()
            .map(|(index, kind)| match kind {
                ProductKind::DetectionObservation => {
                    detection_envelope(&format!("product.{index}"))
                }
                ProductKind::PhasePick => pick_envelope(&format!("product.{index}")),
                ProductKind::MonitoredSiteState => site_envelope("site.local.1", 1),
                ProductKind::SiteImpact => impact_envelope("site.local.1", 1),
                _ => revised(
                    &format!("product.{index}"),
                    *kind,
                    Lifecycle::Active,
                    1,
                    "detector",
                ),
            })
            .collect();
        let projected = Projected::from_envelopes(&envelopes);

        // Held, every one. A kind that vanished here would be a kind the first
        // real product of which arrives to silence.
        assert_eq!(projected.current().len(), kinds.len());
        // Detection, pick, site, and unavailable-impact payloads have typed
        // views; the remaining kinds are held without pretending one exists.
        assert_eq!(projected.undrawn().len(), kinds.len() - 4);
        assert_eq!(projected.detections().len(), 1);
        assert_eq!(projected.picks().len(), 1);
        assert_eq!(projected.sites().len(), 1);
        assert_eq!(projected.site_impacts().len(), 1);
        // Every recognized payload was valid.
        assert_eq!(projected.undecodable_count(), 0);
    }

    #[test]
    fn monitored_sites_and_unavailable_impacts_are_typed_and_revision_joined() {
        let projected = Projected::from_envelopes(&[
            impact_envelope("site.local.2", 3),
            site_envelope("site.local.2", 3),
            site_envelope("site.local.1", 1),
            impact_envelope("site.local.1", 1),
        ]);

        let site_ids: Vec<&str> = projected
            .sites()
            .iter()
            .map(|site| site.payload.site_id.as_str())
            .collect();
        assert_eq!(site_ids, ["site.local.1", "site.local.2"]);
        let selected = projected.site(&id("site.local.2")).expect("typed site");
        let impacts = projected.site_impacts_for(&selected.payload.site_id, selected.revision);
        assert_eq!(impacts.len(), 1);
        assert_eq!(impacts[0].payload.site_revision, 3);
        assert_eq!(projected.undecodable_count(), 0);
        assert!(projected.current().iter().all(|held| held.drawn));
    }

    #[test]
    fn site_schema_revision_and_impact_identity_mismatches_fail_closed() {
        let mut wrong_site_revision = site_envelope("site.local.1", 1);
        wrong_site_revision.revision = Revision::new(2).expect("positive");

        let mut wrong_impact_identity = impact_envelope("site.local.2", 1);
        wrong_impact_identity.payload["product_id"] =
            serde_json::Value::String("site-impact/a-different-site".to_owned());

        let projected = Projected::from_envelopes(&[wrong_site_revision, wrong_impact_identity]);
        assert!(projected.sites().is_empty());
        assert!(projected.site_impacts().is_empty());
        assert_eq!(projected.undecodable_count(), 2);
        assert!(projected.current().iter().all(|held| held.decode_failed));
    }

    #[test]
    fn duplicate_backend_site_identity_is_ambiguous_not_silently_selected() {
        let first = site_envelope("site.local.1", 1);
        let mut second = site_envelope("site.local.1", 1);
        second.product_id = id("site-state/alternate-site.local.1");
        let projected = Projected::from_envelopes(&[first, second]);

        assert!(projected.sites().is_empty());
        assert_eq!(projected.undecodable_count(), 2);
        assert!(projected.current().iter().all(|held| held.decode_failed));
        assert!(projected.site(&id("site.local.1")).is_none());
    }

    #[test]
    fn station_products_are_decoded_without_creating_an_event() {
        let projected = Projected::from_envelopes(&[
            pick_envelope("pick.console"),
            detection_envelope("detection.console"),
        ]);
        assert_eq!(projected.detections().len(), 1);
        assert_eq!(projected.picks().len(), 1);
        let candidate = &projected.detections()[0].payload;
        assert!(!candidate.declares_event);
        assert!(!candidate.warning_capability);
        assert_eq!(
            candidate.detector.threshold_basis,
            Some(ThresholdBasis::Unselected)
        );
        assert_eq!(
            projected.picks()[0].payload.candidate_id,
            candidate.candidate_id
        );
        assert!(projected.stations().is_empty());
        assert!(projected.grid().is_none());
        assert!(projected.hypocenter().is_none());
        assert!(projected.current().iter().all(|held| held.drawn));
    }

    #[test]
    fn station_products_keep_publication_and_scientific_effective_clocks_separate() {
        let mut envelope = detection_envelope("detection.clocks");
        envelope.created_utc =
            ProtocolTimestamp::parse("2026-08-20T00:00:02Z").expect("valid creation time");
        envelope.effective_utc =
            ProtocolTimestamp::parse("2026-08-20T00:00:01.5Z").expect("valid effective time");

        let projected = Projected::from_envelopes(&[envelope]);
        let product = &projected.detections()[0];
        assert_eq!(product.created_utc.to_string(), "2026-08-20T00:00:02Z");
        assert_eq!(product.effective_utc.to_string(), "2026-08-20T00:00:01.5Z");
    }

    #[test]
    fn unknown_or_invalid_station_payloads_are_refused_not_partially_drawn() {
        let mut unknown = detection_envelope("detection.unknown");
        unknown.payload_schema_version = "eew.detection-candidate/99".to_owned();
        let mut missing_basis = detection_envelope("detection.missing-basis");
        missing_basis.payload["detector"]
            .as_object_mut()
            .expect("detector object")
            .remove("threshold_basis");

        let projected = Projected::from_envelopes(&[unknown, missing_basis]);
        assert!(projected.detections().is_empty());
        assert_eq!(projected.undecodable_count(), 2);
        assert!(projected.undrawn().is_empty());
        assert!(projected.current().iter().all(|held| held.decode_failed));
    }

    #[test]
    fn immutable_version_one_station_payloads_remain_visible_with_missing_provenance() {
        let mut detection = detection_envelope("detection.v1");
        detection.payload_schema_version = DETECTION_CANDIDATE_SCHEMA_V1.to_owned();
        detection.payload["schema_version"] =
            serde_json::Value::String(DETECTION_CANDIDATE_SCHEMA_V1.to_owned());
        detection.payload["detector"]
            .as_object_mut()
            .expect("detector object")
            .remove("threshold_basis");
        detection.payload["stream"]
            .as_object_mut()
            .expect("stream object")
            .remove("contributing_sources");
        detection
            .payload
            .as_object_mut()
            .expect("detection object")
            .remove("timing");

        let mut pick = pick_envelope("pick.v1");
        pick.payload_schema_version = PHASE_PICK_SCHEMA_V1.to_owned();
        pick.payload["schema_version"] = serde_json::Value::String(PHASE_PICK_SCHEMA_V1.to_owned());
        let picker = pick.payload["picker"]
            .as_object_mut()
            .expect("picker object");
        picker.remove("threshold_basis");
        picker.remove("refiner");
        pick.payload
            .as_object_mut()
            .expect("pick object")
            .remove("timing");

        let projected = Projected::from_envelopes(&[detection, pick]);
        assert_eq!(projected.undecodable_count(), 0);
        assert_eq!(
            projected.detections()[0].payload.detector.threshold_basis,
            None
        );
        assert!(
            projected.detections()[0]
                .payload
                .stream
                .contributing_sources
                .is_empty()
        );
        assert_eq!(projected.picks()[0].payload.picker.threshold_basis, None);
        assert_eq!(projected.picks()[0].payload.picker.refiner, None);
    }

    #[test]
    fn immutable_version_two_station_payloads_remain_visible_without_timing() {
        let mut detection = detection_envelope("detection.v2");
        detection.payload_schema_version = DETECTION_CANDIDATE_SCHEMA_V2.to_owned();
        detection.payload["schema_version"] =
            serde_json::Value::String(DETECTION_CANDIDATE_SCHEMA_V2.to_owned());
        detection
            .payload
            .as_object_mut()
            .expect("detection object")
            .remove("timing");

        let mut pick = pick_envelope("pick.v2");
        pick.payload_schema_version = PHASE_PICK_SCHEMA_V2.to_owned();
        pick.payload["schema_version"] = serde_json::Value::String(PHASE_PICK_SCHEMA_V2.to_owned());
        pick.payload
            .as_object_mut()
            .expect("pick object")
            .remove("timing");

        let projected = Projected::from_envelopes(&[detection, pick]);
        assert_eq!(projected.undecodable_count(), 0);
        assert_eq!(projected.detections().len(), 1);
        assert_eq!(projected.picks().len(), 1);
        assert_eq!(projected.detections()[0].payload.timing, None);
        assert_eq!(projected.picks()[0].payload.timing, None);
    }

    #[test]
    fn a_revision_is_held_beside_the_one_it_supersedes() {
        // A coherent state carries one revision per identity; a client that
        // received both must show both rather than pick, because which is
        // current is the backend's statement and not an inference from order.
        let envelopes = [
            revised(
                "event.1",
                ProductKind::EventHypothesis,
                Lifecycle::Active,
                1,
                "detector",
            ),
            revised(
                "event.1",
                ProductKind::EventHypothesis,
                Lifecycle::Active,
                3,
                "detector",
            ),
        ];
        let projected = Projected::from_envelopes(&envelopes);
        let held = projected.current();
        assert_eq!(held.len(), 2);
        assert_eq!(held[0].revision.get(), 1);
        assert_eq!(held[1].revision.get(), 3);
    }

    #[test]
    fn a_cancelled_product_keeps_its_reason_and_is_not_drawn() {
        let mut cancelled = envelope(
            "station.a",
            ProductKind::StationGroundMotion,
            Lifecycle::Cancelled,
            station("station.a"),
        );
        cancelled.status_reason = Some("the contributing channel was excluded".to_owned());
        let projected = Projected::from_envelopes(&[cancelled]);

        // Not on the map: drawing a withdrawn value presents a retraction as
        // a live measurement.
        assert!(projected.stations().is_empty());
        // But not silent either. The absence has a reason attached to it.
        let withdrawn = projected.withdrawn();
        assert_eq!(withdrawn.len(), 1);
        assert!(!withdrawn[0].drawn);
        assert_eq!(
            withdrawn[0].status_reason.as_deref(),
            Some("the contributing channel was excluded")
        );
        assert!(projected.current().is_empty());
    }

    #[test]
    fn withdrawn_station_products_never_reach_waveform_marker_inputs() {
        let mut detection = detection_envelope("detection.withdrawn");
        detection.lifecycle = Lifecycle::Cancelled;
        detection.status_reason = Some("candidate superseded".to_owned());
        let mut pick = pick_envelope("pick.withdrawn");
        pick.lifecycle = Lifecycle::Expired;
        pick.status_reason = Some("pick validity elapsed".to_owned());

        let projected = Projected::from_envelopes(&[detection, pick]);
        assert!(projected.detections().is_empty());
        assert!(projected.picks().is_empty());
        assert_eq!(projected.withdrawn().len(), 2);
        assert!(projected.withdrawn().iter().all(|held| !held.drawn));
    }

    #[test]
    fn an_expired_product_is_separated_from_one_that_never_arrived() {
        let expired = envelope(
            "decision.1",
            ProductKind::ExperimentalDecision,
            Lifecycle::Expired,
            serde_json::json!({}),
        );
        let projected = Projected::from_envelopes(&[expired]);
        assert_eq!(projected.withdrawn().len(), 1);
        assert_eq!(projected.withdrawn()[0].lifecycle, Lifecycle::Expired);

        // The distinction the ledger exists to preserve.
        let never_arrived = Projected::from_envelopes(&[]);
        assert!(never_arrived.withdrawn().is_empty());
        assert!(never_arrived.current().is_empty());
    }

    #[test]
    fn two_producers_of_one_kind_are_both_held_and_named_as_disagreeing() {
        let envelopes = [
            revised(
                "source.a",
                ProductKind::EventHypothesis,
                Lifecycle::Active,
                1,
                "detector.baseline",
            ),
            revised(
                "source.b",
                ProductKind::EventHypothesis,
                Lifecycle::Active,
                1,
                "detector.challenger",
            ),
        ];
        let projected = Projected::from_envelopes(&envelopes);

        // Neither is discarded. This console has no basis for preferring one
        // component's answer to another's, and a silent choice would hide that
        // a choice was made at all.
        assert_eq!(projected.current().len(), 2);
        assert_eq!(
            projected.contested_kinds(),
            vec![ProductKind::EventHypothesis]
        );
    }

    #[test]
    fn one_producer_of_a_kind_is_not_a_disagreement() {
        let envelopes = [
            revised(
                "source.a",
                ProductKind::EventHypothesis,
                Lifecycle::Active,
                1,
                "detector",
            ),
            revised(
                "source.b",
                ProductKind::EventHypothesis,
                Lifecycle::Active,
                1,
                "detector",
            ),
        ];
        assert!(
            Projected::from_envelopes(&envelopes)
                .contested_kinds()
                .is_empty()
        );
    }

    #[test]
    fn a_withdrawn_product_does_not_count_as_a_disagreement() {
        // Otherwise a cancelled answer would keep contesting a live one for as
        // long as the backend retained it.
        let envelopes = [
            revised(
                "source.a",
                ProductKind::EventHypothesis,
                Lifecycle::Active,
                1,
                "detector.baseline",
            ),
            revised(
                "source.b",
                ProductKind::EventHypothesis,
                Lifecycle::Cancelled,
                1,
                "detector.challenger",
            ),
        ];
        assert!(
            Projected::from_envelopes(&envelopes)
                .contested_kinds()
                .is_empty()
        );
    }

    // Campaign section 9.2: live-shadow state is visible before there is live
    // input, and is fixture-tested rather than waiting for a provider.

    #[test]
    fn the_input_link_is_projected_when_the_backend_describes_it() {
        let health = eew_backend::FeedHealth::bundled();
        let envelope = envelope(
            "feed.health",
            ProductKind::FeedHealth,
            Lifecycle::Active,
            serde_json::to_value(&health).expect("serializable"),
        );
        let projected = Projected::from_envelopes(&[envelope]);
        let feed = projected.feed().expect("the link is projected");

        // The bundled fixture is not a connected provider, and the panel must
        // not be able to say it is.
        assert_eq!(feed.link_state, eew_backend::LinkState::NotConfigured);
        assert_eq!(feed.source_kind, eew_backend::SourceKind::BundledFixture);
        assert_eq!(feed.latency_basis, eew_backend::LatencyBasis::Unavailable);
        assert!(feed.latency.is_empty());
    }

    #[test]
    fn a_feed_with_an_unreadable_payload_is_counted_rather_than_assumed_healthy() {
        // The failure mode this guards: a link whose state could not be read
        // defaulting to "connected" and putting a green chip over an unknown.
        let envelope = envelope(
            "feed.health",
            ProductKind::FeedHealth,
            Lifecycle::Active,
            serde_json::json!({ "schema_version": "eew.product.feed-health/1" }),
        );
        let projected = Projected::from_envelopes(&[envelope]);
        assert!(projected.feed().is_none());
        assert_eq!(projected.undecodable_count(), 1);
    }

    #[test]
    fn a_withdrawn_feed_does_not_keep_describing_the_link() {
        let health = eew_backend::FeedHealth::bundled();
        let envelope = envelope(
            "feed.health",
            ProductKind::FeedHealth,
            Lifecycle::Cancelled,
            serde_json::to_value(&health).expect("serializable"),
        );
        let projected = Projected::from_envelopes(&[envelope]);
        // Retracted, so it is not the current state -- but it is still on the
        // record with its reason, rather than the panel silently emptying.
        assert!(projected.feed().is_none());
        assert_eq!(projected.withdrawn().len(), 1);
    }
}
