//! The bundled deterministic scenario, as products rather than as a picture.
//!
//! This is the fixture the console used to own and build for itself. Moving it
//! here is most of the point of the cutover: the console can no longer be a
//! second producer that happens to agree with the backend, because it no longer
//! has the inputs to produce anything.
//!
//! What it emits is `eew-products` payloads inside protocol envelopes, through
//! the same store and journal that real archive and live products will use.
//! It includes explicit project-authored station detection/pick fixtures so the
//! client path can be inspected without opening real detector outcomes. They
//! are not computed from waveforms, select no threshold, declare no event, and
//! carry no warning capability. Every product carries the synthetic evidence
//! class, and the source is labelled as what it is.

use eew_domain::{DurationNanos, MonotonicTimestamp, UtcTimestamp};
use eew_products::{
    arrival::{
        ArrivalField, ArrivalFieldRequest, Phase, VelocityModel, finite_fault_arrival_field,
    },
    detection::{
        CandidateLatency, DETECTION_CANDIDATE_SCHEMA, DetectionCandidate, DetectorIdentity,
        Eligibility, InputCondition, InputLineage, StreamIdentity, ThresholdBasis,
    },
    geometry::{EARTH_RADIUS_KM, GeoPoint},
    grid::Grid,
    phase_pick::{
        ComponentEvidence, OnsetQuality, OnsetUncertainty, PHASE_PICK_SCHEMA, PhaseFamily,
        PhasePick, PickConfidence, PickState, PickerIdentity, Polarity, RefinerIdentity,
    },
    rupture::{FaultPatch, RectangularFault},
    source::{
        LifecycleState, MagnitudeEstimate, OriginTimeDistribution, SourceGeometry, SourceRevision,
    },
    timing::{
        PickProcessingTiming, StationMonotonicBoundaries, StationProcessingTiming,
        StationUtcBoundaries,
    },
};
use eew_protocol::{
    Lifecycle, LineageKind, LineageReference, Operation, PRODUCT_ENVELOPE_SCHEMA, ProducerIdentity,
    ProductEnvelope, ProductKind, ProtocolTimestamp, Revision,
};
use eew_station::envelope::{candidate_envelope, pick_envelope};

use crate::{BackendError, identity};

/// How long the bundled scenario runs, in nanoseconds.
pub const DURATION_NS: u64 = 40_000_000_000;

/// The scenario's human-readable identity.
pub const NAME: &str = "Bundled finite-fault demo";

/// The evidence class every bundled product carries.
///
/// Named on every product rather than assumed from context. A synthetic
/// fixture that reached a report without saying so would be indistinguishable
/// from an observation.
pub const EVIDENCE_CLASS: &str = "synthetic_reference";

const CENTRE_LAT_DEG: f64 = 35.80;
const CENTRE_LON_DEG: f64 = -117.60;

/// Spatial edition of the authored replay. The original remains reproducible
/// for archived deterministic traces.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DemoExtent {
    /// Original 30 × 30 grid used in frozen traces.
    ReferenceV1,
    /// Archived epicentral field and authored missing-sector example.
    RegionalV2,
    /// Shaking and coverage use the declared finite rupture.
    #[default]
    FiniteFaultV3,
}

const DEMO_CELL_DEGREES: f64 = 0.1;

impl DemoExtent {
    fn grid(self, fault: &RectangularFault) -> Result<Grid, BackendError> {
        let (id, rows, columns) = match self {
            Self::ReferenceV1 => ("bundled-demo-30x30", 30, 30),
            Self::RegionalV2 => ("bundled-demo-regional-v2", 58, 70),
            Self::FiniteFaultV3 => return finite_fault_grid(fault, self.max_distance_km()),
        };
        let half_lat = f64::from(rows) * DEMO_CELL_DEGREES / 2.0;
        let half_lon = f64::from(columns) * DEMO_CELL_DEGREES / 2.0;
        Grid::new(
            id,
            CENTRE_LAT_DEG - half_lat,
            CENTRE_LAT_DEG + half_lat,
            CENTRE_LON_DEG - half_lon,
            CENTRE_LON_DEG + half_lon,
            rows,
            columns,
        )
        .map_err(|_| BackendError::ScenarioUnavailable { part: "grid" })
    }

    const fn max_distance_km(self) -> f64 {
        match self {
            Self::ReferenceV1 => 165.0,
            Self::RegionalV2 | Self::FiniteFaultV3 => 300.0,
        }
    }
}

/// Cover the whole rupture plus the authored attenuation range. Keep a ring
/// of empty cells beyond it so the map boundary never crops a supported cell.
fn finite_fault_grid(fault: &RectangularFault, distance_km: f64) -> Result<Grid, BackendError> {
    let corners = fault
        .corners()
        .map_err(|_| BackendError::ScenarioUnavailable {
            part: "fault corners",
        })?;
    let latitude_pad = (distance_km / EARTH_RADIUS_KM).to_degrees();
    let south = corners
        .iter()
        .map(GeoPoint::latitude_deg)
        .fold(f64::INFINITY, f64::min)
        - latitude_pad;
    let north = corners
        .iter()
        .map(GeoPoint::latitude_deg)
        .fold(f64::NEG_INFINITY, f64::max)
        + latitude_pad;
    let max_latitude = south.abs().max(north.abs());
    if max_latitude + DEMO_CELL_DEGREES >= 90.0 {
        return Err(BackendError::ScenarioUnavailable {
            part: "regional latitude bounds",
        });
    }
    let longitude_pad = latitude_pad / max_latitude.to_radians().cos();
    let west = corners
        .iter()
        .map(GeoPoint::longitude_deg)
        .fold(f64::INFINITY, f64::min)
        - longitude_pad;
    let east = corners
        .iter()
        .map(GeoPoint::longitude_deg)
        .fold(f64::NEG_INFINITY, f64::max)
        + longitude_pad;

    let (south, north, rows) = padded_lattice(south, north);
    let (west, east, columns) = padded_lattice(west, east);
    if south < -90.0 || north > 90.0 || west < -180.0 || east > 180.0 {
        return Err(BackendError::ScenarioUnavailable {
            part: "regional grid bounds",
        });
    }
    Grid::new(
        "bundled-demo-finite-fault-v3",
        south,
        north,
        west,
        east,
        rows,
        columns,
    )
    .map_err(|_| BackendError::ScenarioUnavailable {
        part: "finite fault grid",
    })
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "The authored regional bounds give a positive integral number of 0.1-degree cells."
)]
fn padded_lattice(min: f64, max: f64) -> (f64, f64, u32) {
    let lower_edge = (min / DEMO_CELL_DEGREES).floor() - 1.0;
    let upper_edge = (max / DEMO_CELL_DEGREES).ceil() + 1.0;
    (
        lower_edge * DEMO_CELL_DEGREES,
        upper_edge * DEMO_CELL_DEGREES,
        (upper_edge - lower_edge) as u32,
    )
}

/// One scripted publication: when it happens and what it says.
#[derive(Clone, Debug)]
pub struct ScheduledProduct {
    /// Offset from the start of the scenario.
    pub at_ns: u64,
    pub operation: Operation,
    pub envelope: ProductEnvelope,
}

/// The bundled scenario's products and their schedule.
#[derive(Clone, Debug)]
pub struct BundledScenario {
    schedule: Vec<ScheduledProduct>,
}

impl BundledScenario {
    /// Builds the scenario. Deterministic: no clock, no randomness, no input.
    ///
    /// # Errors
    ///
    /// Returns [`BackendError::ScenarioUnavailable`] when a product constructor
    /// refuses its fixed inputs, which would mean a contract in `eew-products`
    /// changed under the fixture rather than that anything is wrong at runtime.
    pub fn build(
        producer: &ProducerIdentity,
        origin: ProtocolTimestamp,
    ) -> Result<Self, BackendError> {
        Self::with_extent(producer, origin, DemoExtent::default())
    }

    pub(crate) fn with_extent(
        producer: &ProducerIdentity,
        origin: ProtocolTimestamp,
        extent: DemoExtent,
    ) -> Result<Self, BackendError> {
        let fault = RectangularFault::new(
            GeoPoint::new(35.77, -117.60, 8.0)
                .map_err(|_| BackendError::ScenarioUnavailable { part: "hypocenter" })?,
            320.0,
            85.0,
            40.0,
            12.0,
            0.30,
            0.55,
            2.8,
        )
        .map_err(|_| BackendError::ScenarioUnavailable { part: "fault" })?;
        let grid = extent.grid(&fault)?;
        let patches = fault
            .discretize(20, 6)
            .map_err(|_| BackendError::ScenarioUnavailable { part: "patches" })?;
        let model = VelocityModel::new("constant_regional_reference_v1", 6.1, 3.55, 0.06).map_err(
            |_| BackendError::ScenarioUnavailable {
                part: "velocity model",
            },
        )?;

        let mut schedule = Vec::new();

        // The service says it is up before it says anything scientific. A
        // console that saw products first would have no way to distinguish a
        // backend that is working from one that has said nothing yet.
        schedule.push(ScheduledProduct {
            at_ns: 0,
            operation: Operation::Upsert,
            envelope: envelope(
                producer,
                origin,
                "service.health",
                ProductKind::ServiceHealth,
                "eew.product.service-health/1",
                Revision::FIRST,
                Lifecycle::Active,
                Vec::new(),
                serde_json::json!({
                    "schema_version": "eew.product.service-health/1",
                    "state": "serving",
                    "mode": "offline_demo",
                    "scenario": NAME,
                    "evidence_class": EVIDENCE_CLASS,
                    "warning_capability": false,
                }),
            )?,
        });

        // Station state, then the fields, then the motion grid: the order a
        // real pipeline would produce them in, so the console's arrival
        // ordering is exercised by the fixture rather than assumed.
        let stations = match extent {
            DemoExtent::FiniteFaultV3 => crate::demo_stations::finite_fault_stations(&fault)?,
            DemoExtent::ReferenceV1 | DemoExtent::RegionalV2 => crate::demo_stations::build(&grid)?,
        };
        for (index, station) in stations.iter().enumerate() {
            schedule.push(ScheduledProduct {
                at_ns: 0,
                operation: Operation::Upsert,
                envelope: envelope(
                    producer,
                    origin,
                    &format!("station.{index}"),
                    ProductKind::StationGroundMotion,
                    "eew.product.station-observation/1",
                    Revision::FIRST,
                    Lifecycle::Active,
                    Vec::new(),
                    serde_json::to_value(station)
                        .map_err(|_| BackendError::ScenarioUnavailable { part: "station" })?,
                )?,
            });
        }

        // Explicit fixture station products. They exercise the same
        // eew-station envelope contract and client reducer as historical
        // products while making no claim about real detector behavior.
        let candidate = fixture_candidate(origin)?;
        schedule.push(ScheduledProduct {
            at_ns: 2_000_000_000,
            operation: Operation::Upsert,
            envelope: candidate_envelope(
                producer,
                ProtocolTimestamp::from_utc(candidate.created_at_utc),
                Revision::FIRST,
                &candidate,
            )
            .map_err(|_| BackendError::ScenarioUnavailable {
                part: "detection fixture envelope",
            })?,
        });
        let pick = fixture_pick(&candidate)?;
        schedule.push(ScheduledProduct {
            at_ns: 2_500_000_000,
            operation: Operation::Upsert,
            envelope: pick_envelope(
                producer,
                timestamp_after(origin, 2_500_000_000)?,
                Revision::FIRST,
                &pick,
            )
            .map_err(|_| BackendError::ScenarioUnavailable {
                part: "phase-pick fixture envelope",
            })?,
        });

        // The source, before anything derived from it. An arrival field whose
        // source has not been published is a field whose lineage points at
        // nothing, and the console needs the hypocentre to say which way a cell
        // lies from the event.
        let hypocenter = fault
            .hypocenter()
            .map_err(|_| BackendError::ScenarioUnavailable { part: "hypocenter" })?;
        let source = SourceRevision {
            schema_version: SourceRevision::SCHEMA.to_owned(),
            product_id: "event.demo.source".to_owned(),
            revision: 1,
            geometry: SourceGeometry::RectangularFiniteFault {
                hypocenter,
                fault: fault.clone(),
            },
            effective_time_s: 0.0,
            generated_time_s: 1.0,
            origin_time: OriginTimeDistribution::new(0.0, -0.3, 0.4).map_err(|_| {
                BackendError::ScenarioUnavailable {
                    part: "origin time",
                }
            })?,
            horizontal_uncertainty_km: 7.5,
            depth_uncertainty_km: 10.0,
            // The demo estimates no magnitude, and says so rather than
            // publishing a number nothing computed.
            magnitude: MagnitudeEstimate::Unavailable,
            lifecycle: LifecycleState::Growing,
            evidence_class: EVIDENCE_CLASS.to_owned(),
            supersedes_revision: None,
            expiry_time_s: None,
            model_hashes: Vec::new(),
            input_observation_ids: Vec::new(),
        };
        schedule.push(ScheduledProduct {
            at_ns: 1_000_000_000,
            operation: Operation::Upsert,
            envelope: envelope(
                producer,
                origin,
                "event.demo.source",
                ProductKind::SourceRevision,
                SourceRevision::SCHEMA,
                Revision::FIRST,
                Lifecycle::Active,
                Vec::new(),
                serde_json::to_value(&source).map_err(|_| BackendError::ScenarioUnavailable {
                    part: "source revision",
                })?,
            )?,
        });

        // The discretized rupture, which the map draws as it grows.
        schedule.push(ScheduledProduct {
            at_ns: 1_000_000_000,
            operation: Operation::Upsert,
            envelope: envelope(
                producer,
                origin,
                "event.demo.rupture",
                ProductKind::RuptureProgress,
                "eew.product.rupture-patches/1",
                Revision::FIRST,
                Lifecycle::Active,
                vec![lineage(LineageKind::Product, "event.demo.source")?],
                serde_json::to_value(&patches).map_err(|_| BackendError::ScenarioUnavailable {
                    part: "rupture patches",
                })?,
            )?,
        });

        for (phase, at_ns) in [(Phase::P, 2_000_000_000), (Phase::S, 3_000_000_000)] {
            let field = arrival_field(&model, &grid, &patches, phase)?;
            schedule.push(ScheduledProduct {
                at_ns,
                operation: Operation::Upsert,
                envelope: envelope(
                    producer,
                    origin,
                    &format!("arrival.{}", phase.label()),
                    ProductKind::ArrivalField,
                    "eew.product.arrival-field/1",
                    Revision::FIRST,
                    Lifecycle::Active,
                    vec![lineage(LineageKind::Product, "event.demo.source")?],
                    serde_json::to_value(&field).map_err(|_| {
                        BackendError::ScenarioUnavailable {
                            part: "arrival field",
                        }
                    })?,
                )?,
            });
        }

        let motion = match extent {
            DemoExtent::FiniteFaultV3 => {
                crate::demo_stations::finite_fault_motion(&grid, &fault, extent.max_distance_km())?
            }
            DemoExtent::ReferenceV1 | DemoExtent::RegionalV2 => {
                crate::demo_stations::motion(&grid, &hypocenter, extent.max_distance_km())?
            }
        };
        schedule.push(ScheduledProduct {
            at_ns: 5_000_000_000,
            operation: Operation::Upsert,
            envelope: envelope(
                producer,
                origin,
                "ground-motion.grid",
                ProductKind::GroundMotionGrid,
                "eew.product.ground-motion-grid/1",
                Revision::FIRST,
                Lifecycle::Active,
                vec![lineage(LineageKind::Product, "event.demo.source")?],
                serde_json::to_value(&motion).map_err(|_| BackendError::ScenarioUnavailable {
                    part: "ground motion",
                })?,
            )?,
        });

        schedule.sort_by_key(|scheduled| scheduled.at_ns);
        Ok(Self { schedule })
    }

    /// Every publication due in `(after_ns, through_ns]`.
    ///
    /// Half-open at the start so advancing the clock twice never republishes
    /// the same product, and closed at the end so a seek that lands exactly on
    /// a publication instant includes it.
    #[must_use]
    pub fn due_between(&self, after_ns: u64, through_ns: u64) -> Vec<&ScheduledProduct> {
        self.schedule
            .iter()
            .filter(|scheduled| scheduled.at_ns > after_ns && scheduled.at_ns <= through_ns)
            .collect()
    }

    /// Everything scheduled at or before `through_ns`, for a seek or a reset.
    #[must_use]
    pub fn due_through(&self, through_ns: u64) -> Vec<&ScheduledProduct> {
        self.schedule
            .iter()
            .filter(|scheduled| scheduled.at_ns <= through_ns)
            .collect()
    }

    /// How many publications the scenario contains.
    #[must_use]
    pub fn len(&self) -> usize {
        self.schedule.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.schedule.is_empty()
    }
}

fn arrival_field(
    model: &VelocityModel,
    grid: &Grid,
    patches: &[FaultPatch],
    phase: Phase,
) -> Result<ArrivalField, BackendError> {
    finite_fault_arrival_field(
        ArrivalFieldRequest {
            product_id: format!("arrival-{}", phase.label()),
            source_revision_id: "event.demo.source:1".to_owned(),
            phase,
            origin_time_s: 0.0,
            model,
            grid,
            evidence_class: EVIDENCE_CLASS.to_owned(),
        },
        patches,
    )
    .map_err(|_| BackendError::ScenarioUnavailable {
        part: "arrival field",
    })
}

fn timestamp_after(
    origin: ProtocolTimestamp,
    offset_nanos: u64,
) -> Result<ProtocolTimestamp, BackendError> {
    let offset = i64::try_from(offset_nanos).map_err(|_| BackendError::ScenarioUnavailable {
        part: "fixture timestamp",
    })?;
    let value =
        origin
            .unix_nanos()
            .checked_add(offset)
            .ok_or(BackendError::ScenarioUnavailable {
                part: "fixture timestamp",
            })?;
    UtcTimestamp::from_unix_nanos(value)
        .map(ProtocolTimestamp::from_utc)
        .map_err(|_| BackendError::ScenarioUnavailable {
            part: "fixture timestamp",
        })
}

fn fixture_candidate(origin: ProtocolTimestamp) -> Result<DetectionCandidate, BackendError> {
    let first_crossing = timestamp_after(origin, 1_500_000_000)?.utc();
    let timing = fixture_station_timing(origin)?;
    let candidate = DetectionCandidate {
        schema_version: DETECTION_CANDIDATE_SCHEMA.to_owned(),
        candidate_id: "bundled.synthetic.candidate.1".to_owned(),
        stream: StreamIdentity {
            canonical_source: "FDSN:XF_DEMO_00_H_H_Z".to_owned(),
            network: "XF".to_owned(),
            station: "DEMO".to_owned(),
            provider: "bundled-synthetic-fixture".to_owned(),
            metadata_epoch: "bundled-synthetic-epoch/1".to_owned(),
            component: None,
            contributing_sources: vec![
                "FDSN:XF_DEMO_00_H_H_Z".to_owned(),
                "FDSN:XF_DEMO_00_H_H_N".to_owned(),
                "FDSN:XF_DEMO_00_H_H_E".to_owned(),
            ],
        },
        detector: DetectorIdentity {
            detector: "bundled-synthetic-threshold-crossing".to_owned(),
            detector_version: "eew-backend/bundled-synthetic-detection/1".to_owned(),
            configuration_sha256: "0".repeat(64),
            threshold_version: "unselected/fixture-1".to_owned(),
            threshold_basis: Some(ThresholdBasis::Unselected),
        },
        first_sample_utc: origin.utc(),
        latest_sample_utc: timestamp_after(origin, 2_000_000_000)?.utc(),
        created_at_utc: timestamp_after(origin, 2_000_000_000)?.utc(),
        created_at_monotonic: MonotonicTimestamp::from_nanos(2_000_000_000),
        first_crossing_utc: first_crossing,
        characteristic_value: 5.0,
        threshold: 4.0,
        peak_characteristic_value: 6.0,
        eligibility: Eligibility::Eligible,
        eligibility_reasons: Vec::new(),
        condition: InputCondition::default(),
        lineage: InputLineage {
            pipeline_identity: "bundled-synthetic-detector-input/1".to_owned(),
            unit: "synthetic normalized unit".to_owned(),
            response_corrected: false,
            sample_rate_hz: 50.0,
            canonical_orientation: true,
            reset_reasons: vec!["fixture_start".to_owned()],
            source_reference: None,
        },
        latency: CandidateLatency {
            observation_wait_nanos: Some(timing.arrival_to_product.duration.nanos()),
            preprocessing_nanos: Some(timing.preprocessing_compute.duration.nanos()),
            queue_nanos: Some(timing.adapter_handoff.duration.nanos()),
            compute_nanos: Some(timing.adapter_compute.duration.nanos()),
        },
        timing: Some(timing),
        declares_event: false,
        experimental: true,
        warning_capability: false,
    };
    candidate
        .validate()
        .map_err(|_| BackendError::ScenarioUnavailable {
            part: "detection fixture",
        })?;
    Ok(candidate)
}

fn fixture_pick(candidate: &DetectionCandidate) -> Result<PhasePick, BackendError> {
    let station_timing = candidate
        .timing
        .clone()
        .ok_or(BackendError::ScenarioUnavailable {
            part: "detection fixture timing",
        })?;
    let pick = PhasePick {
        schema_version: PHASE_PICK_SCHEMA.to_owned(),
        pick_id: "bundled.synthetic.pick.1".to_owned(),
        candidate_id: candidate.candidate_id.clone(),
        picker: PickerIdentity {
            algorithm: "bundled-synthetic-three-component-p".to_owned(),
            algorithm_version: "eew-backend/bundled-synthetic-pick/1".to_owned(),
            model_id: None,
            training_provenance: None,
            matching_version: "unselected/fixture-1".to_owned(),
            debounce_version: "unselected/fixture-1".to_owned(),
            threshold_version: "unselected/fixture-1".to_owned(),
            threshold_basis: Some(ThresholdBasis::Unselected),
            refiner: Some(RefinerIdentity {
                algorithm: "bundled-synthetic-refiner".to_owned(),
                algorithm_version: "eew-backend/bundled-synthetic-refiner/1".to_owned(),
                configuration_version: "unselected/fixture-1".to_owned(),
                threshold_basis: Some(ThresholdBasis::Unselected),
            }),
        },
        family: PhaseFamily::P,
        detailed_phase: None,
        onset_utc: candidate.first_crossing_utc,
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
            station_timing,
            DurationNanos::from_nanos(500_000_000),
        )),
        experimental: true,
        warning_capability: false,
    };
    pick.validate()
        .map_err(|_| BackendError::ScenarioUnavailable {
            part: "phase-pick fixture",
        })?;
    Ok(pick)
}

fn fixture_station_timing(
    origin: ProtocolTimestamp,
) -> Result<StationProcessingTiming, BackendError> {
    StationProcessingTiming::from_boundaries(
        StationUtcBoundaries {
            preprocessing_started_at: timestamp_after(origin, 1_800_000_000)?.utc(),
            preprocessing_completed_at: timestamp_after(origin, 1_900_000_000)?.utc(),
            product_created_at: timestamp_after(origin, 2_000_000_000)?.utc(),
        },
        StationMonotonicBoundaries {
            first_observed_at: MonotonicTimestamp::from_nanos(0),
            preprocessing_started_at: MonotonicTimestamp::from_nanos(1_800_000_000),
            preprocessing_completed_at: MonotonicTimestamp::from_nanos(1_900_000_000),
            adapter_started_at: MonotonicTimestamp::from_nanos(1_950_000_000),
            product_created_at: MonotonicTimestamp::from_nanos(2_000_000_000),
        },
    )
    .map_err(|_| BackendError::ScenarioUnavailable {
        part: "station timing fixture",
    })
}

pub(crate) fn lineage(kind: LineageKind, id: &str) -> Result<LineageReference, BackendError> {
    Ok(LineageReference {
        kind,
        id: identity(id)?,
        sha256: None,
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "an envelope has this many fields; a builder would hide which are required"
)]
pub(crate) fn envelope(
    producer: &ProducerIdentity,
    origin: ProtocolTimestamp,
    product_id: &str,
    product_kind: ProductKind,
    payload_schema_version: &str,
    revision: Revision,
    lifecycle: Lifecycle,
    lineage: Vec<LineageReference>,
    payload: serde_json::Value,
) -> Result<ProductEnvelope, BackendError> {
    Ok(ProductEnvelope {
        schema_version: PRODUCT_ENVELOPE_SCHEMA.to_owned(),
        product_id: identity(product_id)?,
        product_kind,
        payload_schema_version: payload_schema_version.to_owned(),
        revision,
        lifecycle,
        created_utc: origin,
        effective_utc: origin,
        expiry_utc: None,
        producer: producer.clone(),
        lineage,
        status_reason: None,
        canonical_content: None,
        payload,
    })
}

/// The product that says which historical session is open.
///
/// Published when a session is verified, so a console can show what it is
/// replaying, what that material was checked against, and what it actually
/// held. The last part matters: a session whose files verified but whose
/// records would not admit is a session that will draw less than it promised,
/// and the difference has to be visible rather than inferred from an empty
/// trace.
///
/// # Errors
///
/// Returns [`BackendError`] when an identifier is not usable.
pub fn session_envelope(
    producer: &ProducerIdentity,
    origin: ProtocolTimestamp,
    descriptor: &crate::historical::HistoricalSession,
    records_read: usize,
    records_refused: usize,
    scientific_run: &crate::detection::DetectionRunSummary,
) -> Result<ProductEnvelope, BackendError> {
    envelope(
        producer,
        origin,
        "session.open",
        ProductKind::HistoricalSession,
        crate::historical::HISTORICAL_SESSION_SCHEMA,
        Revision::FIRST,
        Lifecycle::Active,
        Vec::new(),
        serde_json::json!({
            "schema_version": crate::historical::HISTORICAL_SESSION_SCHEMA,
            "session_id": descriptor.session_id,
            "evidence_class": descriptor.evidence_class,
            "provider": descriptor.provider,
            "endpoint": descriptor.endpoint,
            "start_unix_nanos": descriptor.start_unix_nanos,
            "end_exclusive_unix_nanos": descriptor.end_exclusive_unix_nanos,
            "channels": descriptor.channels,
            "file_count": descriptor.files.len(),
            "records_read": records_read,
            "records_refused": records_refused,
            "scientific_run": scientific_run,
            "external_reference": descriptor.external_reference,
        }),
    )
}

/// The product that carries a user-supplied reviewed catalogue entry.
///
/// Published as a `source_revision` whose geometry is `ExternalReviewedSource`,
/// which is the representation `eew-products` already has for exactly this: an
/// answer that came from an authority rather than from this system. The
/// provider name travels inside the geometry, so a consumer that reads the
/// source cannot fail to see whose it is.
///
/// It is not a detection and must never be presented as one. Three things
/// enforce that rather than a comment asking for it: the geometry variant says
/// where it came from, the magnitude is carried only when the authority
/// published one, and the evidence class is the session's own.
///
/// # Errors
///
/// Returns [`BackendError`] when an identifier is not usable or the reference
/// carries coordinates outside the supported domain.
pub fn external_reference_envelope(
    producer: &ProducerIdentity,
    origin: ProtocolTimestamp,
    reference: &crate::historical::ExternalReference,
    evidence_class: &str,
) -> Result<ProductEnvelope, BackendError> {
    let hypocenter = GeoPoint::new(
        reference.latitude_degrees,
        reference.longitude_degrees,
        reference.depth_km,
    )
    .map_err(|_| BackendError::ScenarioUnavailable {
        part: "external reference hypocentre",
    })?;

    let magnitude = match (reference.magnitude, reference.magnitude_scale.as_ref()) {
        // The authority's own value and its own scale, together. A magnitude
        // without its scale is a number that cannot be compared with anything.
        //
        // `Calibrated` is the right state: a reviewed catalogue magnitude came
        // from a method calibrated against reviewed data, which is what that
        // variant means. What keeps it from reading as *this* system's
        // calibrated estimate is the geometry beside it, which names the
        // authority it came from. No uncertainty is invented -- the authority
        // published a value, and widening it here would be adding an error bar
        // nobody computed.
        (Some(value), Some(scale)) => MagnitudeEstimate::Calibrated {
            value,
            scale: scale.clone(),
            uncertainty: None,
        },
        // Anything else is unavailable, which is not the same as zero and not
        // the same as this system having estimated one.
        _ => MagnitudeEstimate::Unavailable,
    };

    let revision = SourceRevision {
        schema_version: SourceRevision::SCHEMA.to_owned(),
        product_id: format!("external.{}.{}", reference.authority, reference.event_id),
        revision: 1,
        geometry: SourceGeometry::ExternalReviewedSource {
            hypocenter,
            provider: reference.authority.clone(),
        },
        effective_time_s: 0.0,
        generated_time_s: 0.0,
        // The authority's origin time, with no uncertainty of this system's
        // invention: a reviewed origin is a point, and widening it here would
        // be adding an error bar nobody computed.
        origin_time: OriginTimeDistribution::new(0.0, 0.0, 0.0).map_err(|_| {
            BackendError::ScenarioUnavailable {
                part: "external origin time",
            }
        })?,
        horizontal_uncertainty_km: 0.0,
        depth_uncertainty_km: 0.0,
        magnitude,
        lifecycle: LifecycleState::Final,
        evidence_class: evidence_class.to_owned(),
        supersedes_revision: None,
        expiry_time_s: None,
        model_hashes: Vec::new(),
        input_observation_ids: Vec::new(),
    };

    envelope(
        producer,
        origin,
        &format!("external.{}", reference.event_id),
        ProductKind::SourceRevision,
        SourceRevision::SCHEMA,
        Revision::FIRST,
        Lifecycle::Final,
        vec![lineage(LineageKind::InputLedger, "session.open")?],
        serde_json::to_value(&revision).map_err(|_| BackendError::ScenarioUnavailable {
            part: "external reference",
        })?,
    )
}

/// The product that carries a redacted diagnostic bundle.
///
/// # Errors
///
/// Returns [`BackendError`] when an identifier is not usable or the bundle will
/// not serialize.
pub fn diagnostic_envelope(
    producer: &ProducerIdentity,
    origin: ProtocolTimestamp,
    product_id: &str,
    revision: Revision,
    bundle: &crate::diagnostics::DiagnosticBundle,
) -> Result<ProductEnvelope, BackendError> {
    envelope(
        producer,
        origin,
        product_id,
        ProductKind::DiagnosticEvent,
        crate::diagnostics::DIAGNOSTIC_BUNDLE_SCHEMA,
        revision,
        Lifecycle::Active,
        Vec::new(),
        serde_json::to_value(bundle).map_err(|_| BackendError::ScenarioUnavailable {
            part: "diagnostic bundle",
        })?,
    )
}

/// The product that carries the state of the input link.
///
/// Published whether or not anything is attached. A console with no feed-health
/// product cannot tell "no provider is configured" from "the panel has not been
/// written", and campaign section 9.2 exists to make the first of those a state
/// the user can read.
///
/// # Errors
///
/// Returns [`BackendError`] when an identifier is not usable or the health will
/// not serialize.
pub fn feed_envelope(
    producer: &ProducerIdentity,
    origin: ProtocolTimestamp,
    revision: Revision,
    health: &crate::feed::FeedHealth,
) -> Result<ProductEnvelope, BackendError> {
    envelope(
        producer,
        origin,
        "feed.health",
        ProductKind::FeedHealth,
        crate::feed::FEED_HEALTH_SCHEMA,
        revision,
        Lifecycle::Active,
        Vec::new(),
        serde_json::to_value(health).map_err(|_| BackendError::ScenarioUnavailable {
            part: "feed health",
        })?,
    )
}

/// The product that carries one channel's waveform viewport.
///
/// # Errors
///
/// Returns [`BackendError`] when an identifier is not usable or the viewport
/// will not serialize.
pub fn viewport_envelope(
    producer: &ProducerIdentity,
    origin: ProtocolTimestamp,
    product_id: &str,
    revision: Revision,
    viewport: &crate::waveform::WaveformViewport,
) -> Result<ProductEnvelope, BackendError> {
    viewport_envelope_with_lineage(
        producer,
        origin,
        product_id,
        revision,
        viewport,
        vec![lineage(LineageKind::InputLedger, "session.open")?],
    )
}

pub(crate) fn viewport_envelope_with_lineage(
    producer: &ProducerIdentity,
    origin: ProtocolTimestamp,
    product_id: &str,
    revision: Revision,
    viewport: &crate::waveform::WaveformViewport,
    lineage: Vec<LineageReference>,
) -> Result<ProductEnvelope, BackendError> {
    envelope(
        producer,
        origin,
        product_id,
        ProductKind::WaveformViewport,
        crate::waveform::WAVEFORM_VIEWPORT_SCHEMA,
        revision,
        Lifecycle::Active,
        lineage,
        serde_json::to_value(viewport).map_err(|_| BackendError::ScenarioUnavailable {
            part: "waveform viewport",
        })?,
    )
}

#[cfg(test)]
mod tests {
    use super::{BundledScenario, DURATION_NS};
    use crate::test_support::{origin, producer};
    use eew_products::{
        detection::{DetectionCandidate, ThresholdBasis},
        phase_pick::{PhasePick, PickState},
    };
    use eew_protocol::ProductKind;

    #[test]
    fn the_scenario_builds_deterministically() {
        let first = BundledScenario::build(&producer(), origin()).expect("builds");
        let second = BundledScenario::build(&producer(), origin()).expect("builds");
        assert_eq!(first.len(), second.len());
        assert!(!first.is_empty());
        for (left, right) in first
            .due_through(DURATION_NS)
            .iter()
            .zip(second.due_through(DURATION_NS))
        {
            assert_eq!(left.at_ns, right.at_ns);
            assert_eq!(left.envelope, right.envelope);
        }
    }

    #[test]
    fn default_shaking_covers_the_rupture_from_every_bearing_and_clears_all_four_edges()
    -> Result<(), Box<dyn std::error::Error>> {
        use eew_products::{
            geometry::{great_circle_km, offset_to_geopoint},
            ground_motion::{CellQuality, GroundMotionGrid},
            source::{SourceGeometry, SourceRevision},
        };
        let scenario = BundledScenario::build(&producer(), origin()).unwrap();
        let products = scenario.due_through(DURATION_NS);
        let payload = |kind| {
            &products
                .iter()
                .find(|p| p.envelope.product_kind == kind)
                .unwrap()
                .envelope
                .payload
        };
        let field: GroundMotionGrid =
            serde_json::from_value(payload(ProductKind::GroundMotionGrid).clone()).unwrap();
        let source: SourceRevision =
            serde_json::from_value(payload(ProductKind::SourceRevision).clone()).unwrap();
        let SourceGeometry::RectangularFiniteFault { hypocenter, fault } = source.geometry else {
            return Err("expected finite demo fault".into());
        };
        assert_eq!(field.model_id, "synthetic_finite_fault_rrup_v1");
        let grid = &field.grid;
        let mut beyond_epicentral_circle = 0;
        for row in 0..grid.rows() {
            for column in 0..grid.columns() {
                let i = (row * grid.columns() + column) as usize;
                let cell = grid.cell_center(row, column).unwrap();
                let epicentral = great_circle_km(&cell, &hypocenter);
                let reported = field.quality[i] == CellQuality::Ok;
                // This entire annulus, including the former southeast gap,
                // is strictly within range of at least the hypocentre.
                if (110.0..=250.0).contains(&epicentral) {
                    assert!(reported, "unexpected interior hole at {row},{column}");
                }
                assert_eq!(reported, fault.distance_to_surface_km(&cell) <= 300.0);
                if row == 0 || column == 0 || row + 1 == grid.rows() || column + 1 == grid.columns()
                {
                    assert!(!reported, "field clipped at {row},{column}");
                }
                if reported && epicentral > 300.0 {
                    beyond_epicentral_circle += 1;
                }
            }
        }
        assert!(
            beyond_epicentral_circle > 0,
            "support still centred on the hypocentre"
        );
        // Equal-radius targets: one toward the long, NW end and one across strike.
        let value_at = |bearing: f64| {
            let (east, north) = bearing.to_radians().sin_cos();
            let target = offset_to_geopoint(&hypocenter, 30.0 * east, 30.0 * north, 0.0).unwrap();
            let (row, column) = grid
                .cell_containing(target.latitude_deg(), target.longitude_deg())
                .unwrap();
            field.values[(row * grid.columns() + column) as usize]
        };
        assert!(value_at(320.0) > 2.0 * value_at(50.0));
        assert!(field.support_count.iter().all(|count| *count == 0));
        Ok(())
    }

    #[test]
    fn regional_bounds_follow_the_fault_when_it_moves_or_rotates()
    -> Result<(), Box<dyn std::error::Error>> {
        use eew_products::{
            geometry::{GeoPoint, offset_to_geopoint},
            rupture::RectangularFault,
        };
        for (lat, lon) in [(35.0, -117.0), (44.0, 142.0)] {
            let center = GeoPoint::new(lat, lon, 8.0)?;
            let fault =
                |strike| RectangularFault::new(center, strike, 80.0, 100.0, 8.0, 0.5, 0.5, 2.8);
            let north = super::finite_fault_grid(&fault(0.0)?, 50.0)?;
            let east_fault = fault(90.0)?;
            let east = super::finite_fault_grid(&east_fault, 50.0)?;
            assert!(north.rows() > east.rows() && east.columns() > north.columns());
            for tip in east_fault.corners()? {
                for (e, n) in [(50.0, 0.0), (-50.0, 0.0), (0.0, 50.0), (0.0, -50.0)] {
                    let edge = offset_to_geopoint(&tip, e, n, 0.0)?;
                    let (row, col) = east
                        .cell_containing(edge.latitude_deg(), edge.longitude_deg())
                        .ok_or("cropped fault buffer")?;
                    assert!(
                        row > 0 && row + 1 < east.rows() && col > 0 && col + 1 < east.columns()
                    );
                }
            }
        }
        Ok(())
    }

    #[test]
    fn regional_v2_preserves_the_archived_epicentral_field_on_the_reference_lattice()
    -> Result<(), Box<dyn std::error::Error>> {
        use eew_products::{
            geometry::great_circle_km,
            ground_motion::{CellQuality, GroundMotionGrid},
        };
        let scenario =
            BundledScenario::with_extent(&producer(), origin(), super::DemoExtent::RegionalV2)
                .unwrap();
        let scheduled = scenario.due_through(DURATION_NS);
        let payload = &scheduled
            .iter()
            .find(|item| item.envelope.product_kind == ProductKind::GroundMotionGrid)
            .unwrap()
            .envelope
            .payload;
        let field: GroundMotionGrid = serde_json::from_value(payload.clone()).unwrap();
        let grid = &field.grid;
        let source_payload = &scheduled
            .iter()
            .find(|item| item.envelope.product_kind == ProductKind::SourceRevision)
            .unwrap()
            .envelope
            .payload;
        let revision: eew_products::source::SourceRevision =
            serde_json::from_value(source_payload.clone()).unwrap();
        let eew_products::source::SourceGeometry::RectangularFiniteFault { fault, .. } =
            &revision.geometry
        else {
            return Err("expected the authored rupture".into());
        };
        let old = super::DemoExtent::ReferenceV1.grid(fault).unwrap();
        let source = revision.geometry.hypocenter().unwrap();
        let legacy = crate::demo_stations::motion(&old, source, 165.0).unwrap();
        assert_eq!((grid.rows(), grid.columns()), (58, 70));
        let mut reported_beyond = [false; 4];
        for row in 0..grid.rows() {
            for col in 0..grid.columns() {
                let index = (row * grid.columns() + col) as usize;
                let center = grid.cell_center(row, col).unwrap();
                let distance = great_circle_km(source, &center);
                let reported = field.quality[index] == CellQuality::Ok;
                if row == 0 || row + 1 == grid.rows() || col == 0 || col + 1 == grid.columns() {
                    assert!(distance > 300.0 && !reported, "clipped edge at {row},{col}");
                }
                let lat = center.latitude_deg();
                let lon = center.longitude_deg();
                if let Some((r, c)) = old.cell_containing(lat, lon) {
                    let original = old.cell_center(r, c).unwrap();
                    assert!(great_circle_km(&center, &original) < 1e-8);
                    let previous = (r * old.columns() + c) as usize;
                    assert!((legacy.values[previous] - field.values[index]).abs() < 1e-8);
                    if distance <= 165.0 {
                        assert_eq!(field.quality[index], legacy.quality[previous]);
                    }
                }
                if reported && distance > 165.0 {
                    assert!(distance <= 300.0 && field.extrapolated[index]);
                    assert_eq!(field.support_count[index], 0);
                    for (seen, outside) in reported_beyond.iter_mut().zip([
                        lat > old.max_latitude_deg(),
                        lat < old.min_latitude_deg(),
                        lon < old.min_longitude_deg(),
                        lon > old.max_longitude_deg(),
                    ]) {
                        *seen |= outside;
                    }
                }
            }
        }
        assert_eq!(reported_beyond, [true; 4]);
        Ok(())
    }

    #[test]
    fn advancing_never_republishes_the_same_product() {
        let scenario = BundledScenario::build(&producer(), origin()).expect("builds");
        let mut seen = 0_usize;
        let mut at = 0_u64;
        // Walk the whole scenario in one-second steps and count. The half-open
        // window is what makes this equal the total rather than exceed it.
        while at < DURATION_NS {
            let next = at + 1_000_000_000;
            seen += scenario.due_between(at, next).len();
            at = next;
        }
        // Everything except the products scheduled at exactly zero, which the
        // first advance cannot include because its window opens after zero.
        let at_origin = scenario.due_between(0, 0).len();
        assert_eq!(
            seen + scenario.due_through(0).len() - at_origin,
            scenario.len()
        );
    }

    #[test]
    fn a_seek_republishes_everything_up_to_that_instant() {
        let scenario = BundledScenario::build(&producer(), origin()).expect("builds");
        let early = scenario.due_through(1_000_000_000).len();
        let later = scenario.due_through(6_000_000_000).len();
        assert!(early > 0, "the demo publishes service health immediately");
        assert!(
            later > early,
            "more products are due by six seconds than by one"
        );
        assert_eq!(scenario.due_through(DURATION_NS).len(), scenario.len());
    }

    #[test]
    fn station_fixture_uses_valid_unselected_non_warning_contracts() {
        let scenario = BundledScenario::build(&producer(), origin()).expect("builds");
        let scheduled = scenario.due_through(DURATION_NS);
        let detections: Vec<_> = scheduled
            .iter()
            .filter(|item| item.envelope.product_kind == ProductKind::DetectionObservation)
            .collect();
        let picks: Vec<_> = scheduled
            .iter()
            .filter(|item| item.envelope.product_kind == ProductKind::PhasePick)
            .collect();

        assert_eq!(detections.len(), 1, "one explicit detection fixture");
        assert_eq!(picks.len(), 1, "one explicit phase-pick fixture");
        assert_eq!(detections[0].at_ns, 2_000_000_000);
        assert_eq!(picks[0].at_ns, 2_500_000_000);

        let candidate: DetectionCandidate =
            serde_json::from_value(detections[0].envelope.payload.clone())
                .expect("the fixture is a detection contract");
        candidate
            .validate()
            .expect("the detection fixture validates");
        assert_eq!(
            candidate.detector.threshold_basis,
            Some(ThresholdBasis::Unselected)
        );
        assert_eq!(candidate.stream.contributing_sources.len(), 3);
        assert!(!candidate.declares_event);
        assert!(candidate.experimental);
        assert!(!candidate.warning_capability);

        let pick: PhasePick = serde_json::from_value(picks[0].envelope.payload.clone())
            .expect("the fixture is a phase-pick contract");
        pick.validate().expect("the phase-pick fixture validates");
        assert_eq!(pick.candidate_id, candidate.candidate_id);
        assert_eq!(
            pick.picker.threshold_basis,
            Some(ThresholdBasis::Unselected)
        );
        assert_eq!(
            pick.picker
                .refiner
                .as_ref()
                .and_then(|refiner| refiner.threshold_basis),
            Some(ThresholdBasis::Unselected)
        );
        assert_eq!(pick.state, PickState::Refined);
        assert!(pick.experimental);
        assert!(!pick.warning_capability);
    }
}
