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

use eew_backend::WaveformViewport;
use eew_products::{
    arrival::ArrivalField,
    geometry::GeoPoint,
    grid::Grid,
    ground_motion::{GroundMotionGrid, ProductKind, StationObservation},
    rupture::FaultPatch,
    source::{SourceGeometry, SourceRevision},
};
use eew_protocol::{ProductEnvelope, ProductKind as EnvelopeKind};

/// The typed products of one coherent backend state.
///
/// Deliberately the same shape the renderer already consumed when the console
/// built these itself. What changed is where they come from, which is the whole
/// of U0: the drawing code did not need to change to stop being a producer.
#[derive(Clone, Debug, Default)]
pub struct Projected {
    grid: Option<Grid>,
    patches: Vec<FaultPatch>,
    arrival_fields: Vec<ArrivalField>,
    motions: Vec<GroundMotionGrid>,
    stations: Vec<StationObservation>,
    hypocenter: Option<GeoPoint>,
    /// Waveform viewports, by the channel they carry.
    viewports: std::collections::BTreeMap<String, WaveformViewport>,
    /// The open historical session, when one has been published.
    session: Option<serde_json::Value>,
    /// A reviewed catalogue entry the session supplied, never a detection.
    external: Option<SourceRevision>,
    /// Products whose payload could not be decoded, by kind.
    ///
    /// Counted rather than discarded silently: a console that quietly drew
    /// less than it was sent would look like a backend that sent less.
    undecodable: Vec<EnvelopeKind>,
}

impl Projected {
    /// Projects one coherent set of envelopes.
    ///
    /// Only current products are drawn. A cancelled or expired product is
    /// retained by the reducer so its absence can be explained, and drawing it
    /// would be presenting a withdrawn value as a live one.
    #[must_use]
    pub fn from_envelopes(envelopes: &[ProductEnvelope]) -> Self {
        let mut projected = Self::default();
        for envelope in envelopes {
            if !envelope.lifecycle.is_current() {
                continue;
            }
            match envelope.product_kind {
                EnvelopeKind::ArrivalField => {
                    match serde_json::from_value::<ArrivalField>(envelope.payload.clone()) {
                        Ok(field) => projected.arrival_fields.push(field),
                        Err(_) => projected.undecodable.push(envelope.product_kind),
                    }
                }
                EnvelopeKind::GroundMotionGrid => {
                    match serde_json::from_value::<GroundMotionGrid>(envelope.payload.clone()) {
                        Ok(motion) => {
                            projected.grid.get_or_insert_with(|| motion.grid.clone());
                            projected.motions.push(motion);
                        }
                        Err(_) => projected.undecodable.push(envelope.product_kind),
                    }
                }
                EnvelopeKind::StationGroundMotion => {
                    match serde_json::from_value::<StationObservation>(envelope.payload.clone()) {
                        Ok(station) => projected.stations.push(station),
                        Err(_) => projected.undecodable.push(envelope.product_kind),
                    }
                }
                EnvelopeKind::WaveformViewport => {
                    match serde_json::from_value::<WaveformViewport>(envelope.payload.clone()) {
                        Ok(viewport) => {
                            projected
                                .viewports
                                .insert(viewport.canonical_source.clone(), viewport);
                        }
                        Err(_) => projected.undecodable.push(envelope.product_kind),
                    }
                }
                // The session travels as its own schema rather than a typed
                // product: what a console shows about it is provenance, and
                // giving it a Rust type here would mean this crate had an
                // opinion about a contract the backend owns.
                EnvelopeKind::HistoricalSession => {
                    projected.session = Some(envelope.payload.clone());
                }
                EnvelopeKind::SourceRevision => {
                    match serde_json::from_value::<SourceRevision>(envelope.payload.clone()) {
                        Ok(source) => {
                            // Which kind of source this is comes from its own
                            // geometry, not from where it arrived or what it is
                            // called. An external reviewed answer and a system
                            // one must never be told apart by a naming
                            // convention that a refactor could break.
                            if matches!(
                                source.geometry,
                                SourceGeometry::ExternalReviewedSource { .. }
                            ) {
                                projected.external = Some(source);
                            } else {
                                projected.hypocenter = source.geometry.hypocenter().cloned();
                            }
                        }
                        Err(_) => projected.undecodable.push(envelope.product_kind),
                    }
                }
                EnvelopeKind::RuptureProgress => {
                    match serde_json::from_value::<Vec<FaultPatch>>(envelope.payload.clone()) {
                        Ok(patches) => projected.patches = patches,
                        Err(_) => projected.undecodable.push(envelope.product_kind),
                    }
                }
                // Every other kind is carried by the reducer and not drawn on
                // the map. Service health, feed health, and session state are
                // status rather than geography.
                _ => {}
            }
        }

        // Arrival fields in a stable display order, so a map does not reorder
        // itself because a delta arrived in a different sequence.
        projected
            .arrival_fields
            .sort_by(|left, right| left.product_id.cmp(&right.product_id));
        projected
            .stations
            .sort_by(|left, right| left.station_id.cmp(&right.station_id));
        projected
            .motions
            .sort_by(|left, right| left.product_id.cmp(&right.product_id));

        // The grid comes from whatever product defines one. An arrival field
        // will do when no motion grid has arrived yet, so the map has an extent
        // as soon as anything geographic does.
        if projected.grid.is_none() {
            projected.grid = projected
                .arrival_fields
                .first()
                .map(|field| field.grid.clone());
        }
        projected
    }

    /// The grid every drawn product is defined on.
    #[must_use]
    pub const fn grid(&self) -> Option<&Grid> {
        self.grid.as_ref()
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

    /// Arrival fields, in display order.
    #[must_use]
    pub fn arrival_fields(&self) -> Vec<&ArrivalField> {
        self.arrival_fields.iter().collect()
    }

    /// Ground-motion products, in product order.
    #[must_use]
    pub fn motions(&self) -> Vec<&GroundMotionGrid> {
        self.motions.iter().collect()
    }

    /// The dominant ground-motion product, when one has arrived.
    #[must_use]
    pub fn dominant_motion(&self) -> Option<&GroundMotionGrid> {
        self.motions.first()
    }

    /// The kind the map is painting, when there is one.
    #[must_use]
    pub fn dominant(&self) -> Option<ProductKind> {
        self.motions.first().map(|motion| motion.product_kind)
    }

    /// The hypocentre, when a source has published one.
    #[must_use]
    pub const fn hypocenter(&self) -> Option<&GeoPoint> {
        self.hypocenter.as_ref()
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
        self.viewports.get(canonical_source)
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
        .advance_to(eew_backend::DURATION_NS)
        .expect("the scenario plays through");
    let envelopes: Vec<_> = service.store().products().into_iter().cloned().collect();
    Projected::from_envelopes(&envelopes)
}

#[cfg(test)]
mod tests {
    use super::Projected;
    use eew_protocol::{
        BuildIdentity, Lifecycle, OpaqueId, PRODUCT_ENVELOPE_SCHEMA, ProducerIdentity,
        ProductEnvelope, ProductKind, ProtocolTimestamp, Revision, Sha256Hex,
    };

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
}
