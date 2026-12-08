//! Live projection of the existing independent motion kernel and native /2 products.

use eew_core::{
    Clock, ClockReading, DetectorInputFrame, MAX_COMPONENT_RECORDS_PER_WINDOW,
    NormalizedWaveformRecord, ResponseCorrectionValidity, StationMotionObserver,
};
use eew_domain::{ContentHash, MonotonicTimestamp, UtcTimestamp};
use eew_products::geometry::GeoPoint;
use eew_products::ground_motion_v2::StationMotionObservation;
use eew_protocol::{Lifecycle, ProducerIdentity, ProductEnvelope, ProtocolTimestamp, Sha256Hex};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

use crate::station_motion::MagnitudeWaveformWindow;
use eew_core::{ResponseCorrectionProfile, WoodAndersonObserver};

pub const MAX_PRODUCTS: usize = 512;
pub const MAX_PRODUCT_BYTES: usize = 15_728_640;
const MAX_GROUPS: usize = 64;
pub(super) const LEASE_NANOS: u64 = 30_000_000_000;
const QUALIFICATION: &str = "experimental live development causal finite-window 0.5–20 Hz station PGA/PGV; native and fixed-FIR converted values distinguished; actual frame completion and monotonic lease boundaries, host UTC and source-clock accuracy unqualified; calibrated uncertainty and broadband/strong-motion qualification unknown; no intensity, interpolation, warning or qualified latency claim";

/// Response-stage evidence in an unavailable regional motion revision.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ResponseEligibility {
    pub window_start_utc: UtcTimestamp,
    pub window_end_exclusive_utc: UtcTimestamp,
    pub incomplete_component_coverage: bool,
    pub channels: Vec<ResponseEligibilityChannel>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ResponseEligibilityChannel {
    pub canonical_source: String,
    pub capture_record_id: String,
    pub metadata_snapshot_sha256: String,
    pub metadata_epoch_sha256: String,
    pub response_sha256: Option<String>,
    pub correction: serde_json::Value,
    pub validity: Option<ResponseCorrectionValidity>,
}

impl ResponseEligibility {
    fn from_frame(frame: &DetectorInputFrame) -> Result<Self, serde_json::Error> {
        let window = frame.component_window().summary();
        let channels = window
            .components
            .iter()
            // The correction stage validates and preserves this component order.
            .zip(&frame.response_correction().summary().channels)
            .map(|(component, response)| {
                let record = &component.normalization;
                Ok(ResponseEligibilityChannel {
                    canonical_source: record.canonical_source.clone(),
                    capture_record_id: response.capture_record_id.clone(),
                    metadata_snapshot_sha256: record.metadata_snapshot_sha256.clone(),
                    metadata_epoch_sha256: record.metadata_epoch_sha256.clone(),
                    response_sha256: record.response_sha256.clone(),
                    correction: serde_json::to_value(&response.availability)?,
                    validity: response.validity.clone(),
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            window_start_utc: window.record_start_utc,
            window_end_exclusive_utc: window.record_end_exclusive_utc,
            incomplete_component_coverage: window.coverage_is_incomplete(),
            channels,
        })
    }

    /// Reads the optional evidence while retaining compatibility with previous revisions.
    #[must_use]
    pub fn from_payload(
        payload: &serde_json::Value,
        motion: &StationMotionObservation,
    ) -> Option<Self> {
        if !motion.inputs.is_empty() || motion.pga.peaks.is_some() || motion.pgv.peaks.is_some() {
            return None;
        }
        let evidence = payload.get("response_eligibility")?;
        let window = payload.get("waveform_health")?.get("component_window")?;
        let channels = evidence.get("channels")?.as_array()?;
        let components = window.get("components")?.as_array()?;
        if channels.len() > MAX_COMPONENT_RECORDS_PER_WINDOW
            || channels.len() != components.len()
            || evidence.get("window_start_utc") != window.get("record_start_utc")
            || evidence.get("window_end_exclusive_utc") != window.get("record_end_exclusive_utc")
            || channels.iter().zip(components).any(|(channel, component)| {
                let normalization = &component["normalization"];
                [
                    "canonical_source",
                    "capture_record_id",
                    "metadata_snapshot_sha256",
                    "metadata_epoch_sha256",
                    "response_sha256",
                ]
                .iter()
                .any(|field| channel.get(*field) != normalization.get(*field))
            })
        {
            return None;
        }
        let decoded = Self::deserialize(evidence).ok()?;
        (decoded.window_start_utc < decoded.window_end_exclusive_utc).then_some(decoded)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Summary {
    pub configuration_sha256: String,
    pub windows: u64,
    pub pga_available: u64,
    pub pgv_available: u64,
    pub expiry_products: u64,
    pub conversion_resets: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
}

struct Group {
    episode: u64,
    active: Option<(ProductEnvelope, MonotonicTimestamp)>,
}

pub(super) struct Publisher {
    observer: StationMotionObserver,
    producer: ProducerIdentity,
    namespace: ContentHash,
    start: UtcTimestamp,
    pipeline: String,
    locations: BTreeMap<(String, ContentHash), GeoPoint>,
    groups: BTreeMap<String, Group>,
    pub summary: Summary,
    invalidated: bool,
    working: bool,
    response: ResponseCorrectionProfile,
    magnitude: Option<WoodAndersonObserver>,
    magnitude_windows: Vec<MagnitudeWaveformWindow>,
    magnitude_failure: Option<String>,
    magnitude_failed: bool,
}

impl Publisher {
    pub fn authority(&self) -> (ContentHash, UtcTimestamp) {
        (self.namespace, self.start)
    }

    /// Rebinds a cleanly finalized working motion publisher for a contiguous
    /// in-process rolling successor run. Keeps warmed motion and Wood–Anderson
    /// filter states while resetting per-run authority, start time, and counters.
    pub fn rebind_for_warm_successor(
        &mut self,
        authority: &str,
        start: UtcTimestamp,
    ) -> Result<(), crate::BackendError> {
        if !self.working
            || !self.groups.is_empty()
            || self.summary.failure.is_some()
            || self.magnitude_failed
        {
            return Err(bad(
                "warm motion handover requires cleanly finalized working motion",
            ));
        }
        eew_protocol::OpaqueId::new("live_motion_authority", authority)?;
        let digest = self.summary.configuration_sha256.clone();
        let namespace = ContentHash::from_bytes(
            Sha256::digest(
                serde_json::to_vec(&("eew-live-motion-authority/1", authority, &digest))
                    .map_err(bad)?,
            )
            .into(),
        );
        self.namespace = namespace;
        self.start = start;
        self.invalidated = false;
        self.magnitude_windows.clear();
        self.summary = Summary {
            configuration_sha256: digest,
            windows: 0,
            pga_available: 0,
            pgv_available: 0,
            expiry_products: 0,
            conversion_resets: 0,
            failure: None,
        };
        Ok(())
    }
    pub fn new(
        producer: &ProducerIdentity,
        pipeline: &str,
        authority: &str,
        start: UtcTimestamp,
        working: bool,
        response: eew_core::ResponseCorrectionProfile,
    ) -> Result<Self, crate::BackendError> {
        eew_protocol::OpaqueId::new("live_motion_authority", authority)?;
        let observer = match response {
            eew_core::ResponseCorrectionProfile::CompensatedAnchorV5 => {
                StationMotionObserver::new(MAX_GROUPS)
            }
            eew_core::ResponseCorrectionProfile::NyquistRegularizedV6 if working => {
                StationMotionObserver::for_nyquist_regularized_response(MAX_GROUPS)
            }
            eew_core::ResponseCorrectionProfile::CompensatedDelaySearchV7 if working => {
                StationMotionObserver::for_delay_search_response(MAX_GROUPS)
            }
            _ => return Err(bad("unsupported physical response for station motion")),
        }
        .map_err(bad)?;
        let configuration = serde_json::to_vec(&(
            if response == eew_core::ResponseCorrectionProfile::NyquistRegularizedV6 {
                "eew-backend/working-station-motion-regularized/1"
            } else if working {
                "eew-backend/working-station-motion/1"
            } else {
                "eew-backend/live-station-motion/1"
            },
            StationMotionObserver::kernel_identity(),
            pipeline,
            MAX_GROUPS,
            LEASE_NANOS,
        ))
        .map_err(bad)?;
        let digest = format!("{:x}", Sha256::digest(configuration));
        let mut producer = producer.clone();
        producer.component = "eew-backend/live-station-motion".to_owned();
        producer.configuration_sha256 = Sha256Hex::parse(&digest).map_err(bad)?;
        let namespace = ContentHash::from_bytes(
            Sha256::digest(
                serde_json::to_vec(&("eew-live-motion-authority/1", authority, &digest))
                    .map_err(bad)?,
            )
            .into(),
        );
        Ok(Self {
            observer,
            producer,
            namespace,
            start,
            pipeline: pipeline.to_owned(),
            locations: BTreeMap::new(),
            groups: BTreeMap::new(),
            invalidated: false,
            working,
            response,
            magnitude: None,
            magnitude_windows: Vec::new(),
            magnitude_failure: None,
            magnitude_failed: false,
            summary: Summary {
                configuration_sha256: digest,
                windows: 0,
                pga_available: 0,
                pgv_available: 0,
                expiry_products: 0,
                conversion_resets: 0,
                failure: None,
            },
        })
    }

    pub fn enable_local_magnitude(&mut self) -> Result<(), crate::BackendError> {
        if self.summary.windows != 0 || self.magnitude.is_some() || !self.working {
            return Err(bad("local magnitude requires fresh working station motion"));
        }
        let observer = match self.response {
            ResponseCorrectionProfile::CompensatedAnchorV5 => WoodAndersonObserver::new(MAX_GROUPS),
            ResponseCorrectionProfile::NyquistRegularizedV6 => {
                WoodAndersonObserver::for_nyquist_regularized_response(MAX_GROUPS)
            }
            ResponseCorrectionProfile::CompensatedDelaySearchV7 => {
                WoodAndersonObserver::for_delay_search_response(MAX_GROUPS)
            }
            _ => return Err(bad("unsupported physical response for local magnitude")),
        }
        .map_err(bad)?;
        self.magnitude = Some(observer);
        Ok(())
    }

    pub fn take_magnitude_windows(&mut self) -> Result<Vec<MagnitudeWaveformWindow>, String> {
        if let Some(reason) = self.magnitude_failure.take() {
            self.magnitude_windows.clear();
            return Err(reason);
        }
        Ok(std::mem::take(&mut self.magnitude_windows))
    }

    pub fn register(
        &mut self,
        record: &NormalizedWaveformRecord,
    ) -> Result<(), crate::BackendError> {
        if self.working {
            // Working frames retain the exact admitted epochs for all contributors.
            return Ok(());
        }
        let epoch = record.metadata().epoch();
        let key = (epoch.source().canonical().to_owned(), epoch.epoch_sha256());
        if !self.locations.contains_key(&key) && self.locations.len() >= 256 {
            return Err(bad("live motion metadata capacity"));
        }
        let point = epoch_location(epoch)?;
        self.locations.insert(key, point);
        Ok(())
    }

    pub fn observe(
        &mut self,
        frame: &DetectorInputFrame,
        clock: &dyn Clock,
    ) -> Result<Vec<ProductEnvelope>, crate::BackendError> {
        let started = clock.now()?;
        let mut products = self.expire(started, false)?;
        let group = &frame.component_window().summary().group;
        let key = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(group).map_err(bad)?)
        );
        if !self.groups.contains_key(&key) && self.groups.len() >= MAX_GROUPS {
            return Err(bad("live motion group capacity"));
        }
        let state = self.groups.entry(key.clone()).or_insert(Group {
            episode: 0,
            active: None,
        });
        let id = if let Some((product, _)) = &state.active {
            product.product_id.as_str().to_owned()
        } else {
            let identity = if self.working {
                // The closed-progress frontier prevents a retired window reopening.
                // Bind a fresh episode to its first actual window, without tombstones.
                serde_json::to_vec(&(
                    self.namespace,
                    &key,
                    frame
                        .component_window()
                        .summary()
                        .window_timing_basis
                        .window_index,
                ))
            } else {
                serde_json::to_vec(&(self.namespace, &key, state.episode))
            }
            .map_err(bad)?;
            format!("live-station-motion.{:x}", Sha256::digest(identity))
        };
        let revision = state.active.as_ref().map_or(Ok(1), |(p, _)| {
            p.revision
                .get()
                .checked_add(1)
                .ok_or_else(|| bad("live motion revision exhausted"))
        })?;
        let motion = self.observer.observe(frame).map_err(bad)?;
        let completed = clock.now()?;
        if completed.monotonic < started.monotonic
            || started.monotonic < frame.summary().processing_completed_at_monotonic
        {
            return Err(bad("live motion processing clock regressed"));
        }
        let deadline = completed
            .monotonic
            .nanos()
            .checked_add(LEASE_NANOS)
            .ok_or_else(|| bad("live motion deadline overflow"))?;
        let location = if self.working {
            let mut point = None;
            for record in frame.component_window().records() {
                let epoch = record.metadata().epoch();
                let observed = epoch_location(epoch)?;
                if point.is_some_and(|previous| previous != observed) {
                    point = None;
                    break;
                }
                point = Some(observed);
            }
            point
        } else {
            crate::station_motion::metadata_location(frame, &self.locations)
        };
        let classes: Vec<_> = frame
            .component_window()
            .summary()
            .components
            .iter()
            .map(|c| c.normalization.evidence_class)
            .collect();
        let evidence = classes
            .first()
            .copied()
            .filter(|first| classes.iter().all(|c| c == first))
            .unwrap_or(eew_domain::EvidenceClass::ComponentOnly)
            // This development publisher also runs on authored replay clocks.
            // Original input classes describe the capture, not its reprocessing.
            .for_historical_replay();
        let evidence = serde_json::to_value(evidence)
            .map_err(bad)?
            .as_str()
            .ok_or_else(|| bad("motion evidence class"))?
            .to_owned();
        let (mut envelope, value) = crate::station_motion::native_window(
            frame,
            &motion,
            crate::station_motion::WindowContext {
                producer: &self.producer,
                id: &id,
                revision,
                location,
                session_start: self.start,
                evidence_class: &evidence,
                pipeline_sha256: &self.pipeline,
                expiry_nanos: i64::try_from(LEASE_NANOS).map_err(bad)?,
                qualification: QUALIFICATION,
                available_at: completed.utc.utc(),
            },
        )?;
        envelope.payload["original_input_evidence_classes"] =
            serde_json::to_value(classes).map_err(bad)?;
        envelope.payload["lease_clock_basis"] =
            serde_json::json!("same-process monotonic; host UTC presentation unqualified");
        envelope.payload["motion_processing_started"] =
            serde_json::to_value(started).map_err(bad)?;
        envelope.payload["motion_processing_completed"] =
            serde_json::to_value(completed).map_err(bad)?;
        if value.inputs.is_empty() {
            // A rejected component is evidence for the refusal, but is not a
            // canonical or resampled input to a physical measurement.
            let eligibility = ResponseEligibility::from_frame(frame).map_err(bad)?;
            envelope.payload["response_eligibility"] =
                serde_json::to_value(eligibility).map_err(bad)?;
        }
        self.summary.windows += 1;
        self.summary.pga_available += u64::from(value.pga.peaks.is_some());
        self.summary.pgv_available += u64::from(value.pgv.peaks.is_some());
        self.summary.conversion_resets += u64::from(motion.reset.is_some());
        state.active = Some((envelope.clone(), MonotonicTimestamp::from_nanos(deadline)));
        if let Some(observer) = self.magnitude.as_mut().filter(|_| !self.magnitude_failed) {
            let observed = (|| {
                let waveform = observer.observe(frame).map_err(bad)?;
                let ready = clock.now()?;
                if ready.monotonic < completed.monotonic || ready.utc < completed.utc {
                    return Err(bad("local magnitude waveform clock regressed"));
                }
                if self.magnitude_windows.len() >= MAX_PRODUCTS {
                    return Err(bad("local magnitude station batch capacity"));
                }
                MagnitudeWaveformWindow::new(
                    group,
                    ready.monotonic.nanos(),
                    &value,
                    &envelope,
                    waveform,
                )
            })();
            match observed {
                Ok(window) => self.magnitude_windows.push(window),
                Err(error) => {
                    observer.reset_all();
                    self.magnitude_windows.clear();
                    self.magnitude_failed = true;
                    self.magnitude_failure = Some(error.to_string());
                }
            }
        }
        products.push(envelope);
        Ok(products)
    }

    pub fn has_active(&self) -> bool {
        self.groups.values().any(|g| g.active.is_some())
    }

    pub fn retire_metadata(
        &mut self,
        group: &eew_core::ComponentGroupKey,
        now: ClockReading,
    ) -> Result<Option<ProductEnvelope>, crate::BackendError> {
        let key = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(group).map_err(bad)?)
        );
        self.observer.reset(group);
        if let Some(observer) = &mut self.magnitude {
            observer.reset(group);
        }
        let Some((mut product, _)) = self.groups.remove(&key).and_then(|g| g.active) else {
            return Ok(None);
        };
        product.revision = product
            .revision
            .next()
            .ok_or_else(|| bad("motion expiry revision exhausted"))?;
        self.summary.expiry_products += 1;
        Ok(Some(terminal(
            product,
            now,
            "superseded station metadata retired",
        )))
    }

    pub fn clear_working_after_withdrawal(&mut self) -> Result<(), crate::BackendError> {
        self.invalidate()?;
        self.groups.clear();
        self.invalidated = false;
        Ok(())
    }

    pub fn invalidate(&mut self) -> Result<(), crate::BackendError> {
        self.observer.reset_all();
        if let Some(observer) = &mut self.magnitude {
            observer.reset_all();
        }
        self.magnitude_windows.clear();
        self.magnitude_failure = None;
        self.magnitude_failed = false;
        self.invalidated = true;
        Ok(())
    }

    pub fn retire_withdrawn(&mut self) -> Result<(), crate::BackendError> {
        // The daemon has already appended withdrawals for its admitted cut.
        // In-flight, unadmitted revisions must not author a second terminal body.
        for group in self.groups.values_mut() {
            if group.active.is_some() {
                let next = group
                    .episode
                    .checked_add(1)
                    .ok_or_else(|| bad("motion episode exhausted"))?;
                group.active = None;
                group.episode = next;
            }
        }
        self.invalidated = false;
        Ok(())
    }

    pub fn expire(
        &mut self,
        now: ClockReading,
        finished: bool,
    ) -> Result<Vec<ProductEnvelope>, crate::BackendError> {
        let mut products = Vec::new();
        for group in self.groups.values_mut() {
            if group.active.as_ref().is_some_and(|(_, deadline)| {
                finished || self.invalidated || now.monotonic >= *deadline
            }) {
                let (mut product, _) = group
                    .active
                    .take()
                    .ok_or_else(|| bad("missing motion expiry"))?;
                product.revision = product
                    .revision
                    .next()
                    .ok_or_else(|| bad("motion expiry revision exhausted"))?;
                group.episode = group
                    .episode
                    .checked_add(1)
                    .ok_or_else(|| bad("motion episode exhausted"))?;
                let reason = if self.invalidated {
                    "known input loss invalidated live station motion"
                } else if finished {
                    "finite live station capture finished"
                } else {
                    "monotonic live station motion lease expired"
                };
                products.push(terminal(product, now, reason));
                self.summary.expiry_products += 1;
            }
        }
        if self.working {
            self.groups.retain(|_, group| group.active.is_some());
        }
        self.invalidated = false;
        Ok(products)
    }
}

fn epoch_location(
    epoch: &eew_ingest::AdmittedChannelEpoch,
) -> Result<GeoPoint, crate::BackendError> {
    GeoPoint::new(
        epoch.latitude_degrees(),
        epoch.longitude_degrees(),
        (epoch.depth_meters() - epoch.elevation_meters()) / 1000.0,
    )
    .map_err(bad)
}

fn terminal(mut product: ProductEnvelope, now: ClockReading, reason: &str) -> ProductEnvelope {
    product.lifecycle = Lifecycle::Expired;
    product.created_utc = ProtocolTimestamp::from_utc(now.utc.utc());
    product.effective_utc = product.created_utc;
    product.expiry_utc = Some(product.created_utc);
    product.status_reason = Some(reason.to_owned());
    product
}

fn bad(reason: impl std::fmt::Display) -> crate::BackendError {
    crate::BackendError::DevelopmentStation {
        reason: reason.to_string(),
    }
}

/// Withdraw retained live motion after a run-wide refusal without waiting for
/// the scientific worker. Original measurement bodies remain unchanged.
pub fn withdrawals(
    history: &[ProductEnvelope],
    now: ClockReading,
    reason: &str,
) -> Result<Vec<ProductEnvelope>, crate::BackendError> {
    let mut latest = BTreeMap::new();
    for product in history {
        latest.insert(product.product_id.clone(), product);
    }
    let mut changes = Vec::new();
    for product in latest.into_values().filter(|p| {
        ((p.product_kind == eew_protocol::ProductKind::StationGroundMotion
            && p.payload_schema_version == eew_products::ground_motion_v2::STATION_MOTION_SCHEMA)
            || matches!(
                p.product_kind,
                eew_protocol::ProductKind::EventHypothesis
                    | eew_protocol::ProductKind::SourceRevision
                    | eew_protocol::ProductKind::ArrivalField
            )
            || (p.product_kind == eew_protocol::ProductKind::GroundMotionGrid
                && p.payload_schema_version == eew_products::direct_motion::LIVE_SCHEMA))
            && p.lifecycle == Lifecycle::Active
    }) {
        let mut withdrawn = product.clone();
        withdrawn.revision = withdrawn
            .revision
            .next()
            .ok_or_else(|| bad("motion refusal revision exhausted"))?;
        withdrawn.lifecycle = Lifecycle::Expired;
        withdrawn.created_utc = ProtocolTimestamp::from_utc(now.utc.utc());
        withdrawn.effective_utc = withdrawn.created_utc;
        withdrawn.expiry_utc = Some(withdrawn.created_utc);
        withdrawn.status_reason = Some(reason.to_owned());
        changes.push(withdrawn);
    }
    Ok(changes)
}
