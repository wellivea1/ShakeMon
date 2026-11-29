//! Historical development source products from explicit references or system picks.
//! Both retain their original evidence basis and availability clock. Provider
//! header grouping/geometry never enters the fit; neither path qualifies warnings.
pub mod live;
mod magnitude;
pub mod prediction;
mod registered;
mod system;
use crate::{
    BackendError,
    archive::ArchiveRead,
    external_phase::{ExternalPhaseSupport, HistoricalPhaseInput},
    historical::HistoricalSession,
    scenario::ScheduledProduct,
};
use eew_core::{
    Clock, ClockReading, EventBirth, EventLifecycleCommand, EventLifecycleLimits,
    EventLifecycleOwner, EventLifecycleRecord, EventLifecycleRef, EventLifecycleState,
    EventReplacementKind, ManualClock,
};
use eew_domain::{
    ContentHash, DurationNanos, EvidenceClass, MonotonicTimestamp, ServerReceiptTimestamp,
    UtcTimestamp,
};
use eew_products::{
    arrival::{ArrivalFieldRequest, Phase, point_source_arrival_field},
    geometry::GeoPoint,
    source::{LifecycleState, MagnitudeEstimate, SourceGeometry},
    source_v2::{OriginTimeEstimate, SourceRevisionV2},
};
use eew_protocol::{
    Lifecycle, Operation, ProducerIdentity, ProductKind, ProtocolTimestamp, Revision,
};
use eew_source::{LocatedHypothesis, Observation, SourceConfig};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, Instant},
};
pub(crate) use system::run_system_cancellable;
pub use system::{IndeterminatePhasePolicy, SystemOnsetSummary, SystemSourceConfig, run_system};

fn magnitude_timeline(
    historical: Option<&HistoricalSession>,
    actual: Option<ClockReading>,
    at: u64,
) -> Result<(magnitude::Timeline<'_>, u64), BackendError> {
    if let Some(now) = actual {
        return Ok((magnitude::Timeline::Regional(now), now.monotonic.nanos()));
    }
    let descriptor = historical.ok_or_else(|| error("magnitude timeline is unavailable"))?;
    Ok((magnitude::Timeline::Historical(descriptor), at))
}

const EVENT_CAPACITY: usize = 128;
const EVENT_EVIDENCE_CAPACITY: usize = 64;
const EVENT_LINEAGE_CAPACITY: usize = 16;

const QUALIFICATION: &str = "uncalibrated development constant-velocity fit; fixed depth assumed; calibrated origin/location uncertainty and clock accuracy unknown; retrospective external phase references with modeled availability; no system picking, H2, warning or captured-latency qualification";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoricalSourceConfig {
    /// Opt-in named conditional reference model; native ML remains unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ground_motion: Option<eew_products::source_prediction::FieldRequest>,
    /// Separate opt-in component-aware California GMICE consumer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intensity: Option<eew_products::source_intensity::FieldConfig>,
    pub fitting: SourceConfig,
    pub availability_delay_nanos: u64,
    pub observation_window_nanos: u64,
    pub event_lease_nanos: u64,
    pub maximum_updates: usize,
    pub maximum_total_evaluations: u64,
}

impl HistoricalSourceConfig {
    pub fn validate(&self) -> Result<(), eew_source::SourceError> {
        self.fitting.validate()?;
        if let Some(config) = &self.ground_motion {
            let validation = match &config.grid {
                Some(grid) => config.on_grid(grid.clone()).validate(),
                None => config.validate_parameters(),
            };
            validation.map_err(|_| {
                eew_source::SourceError::InvalidConfig("source prediction reference configuration")
            })?;
        }
        if let Some(config) = &self.intensity {
            config.validate().map_err(|_| {
                eew_source::SourceError::InvalidConfig("source intensity reference configuration")
            })?;
            if self.ground_motion.is_none() {
                return Err(eew_source::SourceError::InvalidConfig(
                    "source intensity requires prediction children",
                ));
            }
        }
        if self.fitting.maximum_observations > 64
            || self.availability_delay_nanos > 300_000_000_000
            || !(1_000_000_000..=3_600_000_000_000).contains(&self.observation_window_nanos)
            || !(1_000_000_000..=3_600_000_000_000).contains(&self.event_lease_nanos)
            || !(1..=1024).contains(&self.maximum_updates)
            || !(1..=100_000_000).contains(&self.maximum_total_evaluations)
        {
            return Err(eew_source::SourceError::InvalidConfig(
                "historical availability/retention/work limits",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct SourceRunSummary {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system_onsets: Option<SystemOnsetSummary>,
    pub enabled: bool,
    pub qualification: Option<String>,
    pub configuration_sha256: Option<String>,
    pub admitted_observations: usize,
    pub unsupported_phase: usize,
    pub metadata_unavailable: usize,
    pub duplicate_references: usize,
    pub availability_outside_session: usize,
    pub observations_evicted: usize,
    /// Valid regional observations omitted when the working set was full.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observation_capacity_refusals: Option<u64>,
    /// Original regional parents withheld during witness capacity recovery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub witness_capacity_refusals: Option<u64>,
    /// Verified receiver offers withheld during regional registry recovery.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub receiver_capacity_refusals: Option<u64>,
    pub out_of_scope_observations: usize,
    pub updates: usize,
    pub evaluations: u64,
    pub births: usize,
    pub revisions: usize,
}

#[derive(Clone, Debug, Default)]
pub struct SourceRun {
    pub scheduled: Vec<ScheduledProduct>,
    pub summary: SourceRunSummary,
}

fn error(reason: impl ToString) -> BackendError {
    BackendError::HistoricalSessionInvalid {
        reason: format!("development source: {}", reason.to_string()),
    }
}

/// Hash actual interpreted numeric bits, not a re-serialized decimal model.
fn configuration_hash(config: &HistoricalSourceConfig) -> ContentHash {
    let mut hash = Sha256::new();
    match config.fitting.search_strategy {
        eew_source::SearchStrategy::CoarseConsensusV1 => {
            hash.update(b"eew-source-development-interpreted-config/1\0");
        }
        eew_source::SearchStrategy::RefineSeedBeamV1 => {
            hash.update(b"eew-source-development-interpreted-config/2\0refine_seed_beam_v1\0");
        }
        eew_source::SearchStrategy::RevalidatePreviousFitsV1 => {
            hash.update(
                b"eew-source-development-interpreted-config/3\0revalidate_previous_fits_v1\0",
            );
        }
    }
    let f = &config.fitting;
    let g = &f.grid;
    for text in [&f.model.model_id, &g.grid_id] {
        hash.update(u64::try_from(text.len()).unwrap_or(u64::MAX).to_le_bytes());
        hash.update(text.as_bytes());
    }
    for value in [
        f.model.velocity(Phase::P),
        f.model.velocity(Phase::S),
        f.model.fractional_uncertainty(),
        g.min_latitude_deg(),
        g.max_latitude_deg(),
        g.min_longitude_deg(),
        g.max_longitude_deg(),
        f.fixed_depth_km,
        f.residual_tolerance_s,
        f.maximum_distance_km,
    ] {
        hash.update(value.to_bits().to_le_bytes());
    }
    for value in [
        u64::from(g.rows()),
        u64::from(g.columns()),
        u64::try_from(f.minimum_stations).unwrap_or(u64::MAX),
        u64::try_from(f.maximum_hypotheses).unwrap_or(u64::MAX),
        u64::try_from(f.maximum_observations).unwrap_or(u64::MAX),
        u64::from(f.refinement_rounds),
        f.maximum_evaluations,
        config.availability_delay_nanos,
        config.observation_window_nanos,
        config.event_lease_nanos,
        u64::try_from(config.maximum_updates).unwrap_or(u64::MAX),
        config.maximum_total_evaluations,
    ] {
        hash.update(value.to_le_bytes());
    }
    if !f.additional_depths_km.is_empty() {
        hash.update(b"declared-additional-depths-km/1\0");
        hash.update(
            u64::try_from(f.additional_depths_km.len())
                .unwrap_or(u64::MAX)
                .to_le_bytes(),
        );
        for depth in &f.additional_depths_km {
            hash.update(depth.to_bits().to_le_bytes());
        }
    }
    ContentHash::from_bytes(hash.finalize().into())
}

fn magnitude_configuration_hash(
    base: ContentHash,
    descriptor: &HistoricalSession,
    detection: Option<&dyn crate::detection::SourceDetections>,
) -> ContentHash {
    if !magnitude::enabled(descriptor) {
        return base;
    }
    let mut hash = Sha256::new();
    hash.update(b"eew-source-local-magnitude-config/1\0");
    hash.update(base.as_bytes());
    hash.update(eew_core::WoodAndersonObserver::kernel_identity().as_bytes());
    for coefficient in eew_products::local_magnitude::LOCAL_MAGNITUDE_COEFFICIENTS {
        hash.update(coefficient.to_bits().to_le_bytes());
    }
    hash.update(eew_products::local_magnitude::LOCAL_MAGNITUDE_ID.as_bytes());
    hash.update(eew_products::local_magnitude::AGGREGATION_ID.as_bytes());
    hash.update(eew_products::local_magnitude::MAGNITUDE_WINDOW_NANOS.to_le_bytes());
    hash.update(
        u64::try_from(eew_products::local_magnitude::MINIMUM_MAGNITUDE_STATIONS)
            .unwrap_or(u64::MAX)
            .to_le_bytes(),
    );
    for value in eew_products::local_magnitude::REQUEST_SCOPE
        .into_iter()
        .chain(eew_products::local_magnitude::DISTANCE_SCOPE_KM)
    {
        hash.update(value.to_bits().to_le_bytes());
    }

    if let Some(detection) = detection {
        hash.update(detection.summary().configuration_sha256.as_bytes());
    }
    if let Some(config) = descriptor.station_motion_development.as_ref() {
        hash.update(config.expiry_nanos.to_le_bytes());
    }
    ContentHash::from_bytes(hash.finalize().into())
}

struct Track {
    record: EventLifecycleRecord,
    fit: LocatedHypothesis,
    created_s: f64,
}

#[derive(Clone, Copy)]
enum SourceBasis {
    ExternalReferences,
    SystemOnsets { assume_indeterminate_p: bool },
    LiveSystemOnsets { assume_indeterminate_p: bool },
}

impl SourceBasis {
    const fn label(self) -> &'static str {
        match self {
            Self::ExternalReferences => "external_uncertain_phase_reference",
            Self::SystemOnsets { .. } | Self::LiveSystemOnsets { .. } => {
                "unselected_system_phase_pick"
            }
        }
    }

    fn qualification(self, fitting: &SourceConfig) -> std::borrow::Cow<'static, str> {
        let baseline = match self {
            Self::ExternalReferences => QUALIFICATION,
            Self::SystemOnsets {
                assume_indeterminate_p: false,
            } => {
                "uncalibrated development constant-velocity fit from unselected system P/S assessments; indeterminate onsets excluded; fixed depth assumed; calibrated origin/location uncertainty and clock accuracy unknown; modeled complete-record availability; no picking accuracy, H2, warning or captured-latency qualification"
            }
            Self::SystemOnsets {
                assume_indeterminate_p: true,
            } => {
                "uncalibrated development constant-velocity fit from unselected system assessments; conditional P interpretation of indeterminate onsets, original assessments retained; S remains S; fixed depth assumed; calibrated origin/location uncertainty and clock accuracy unknown; modeled complete-record availability; no picking accuracy, H2, warning or captured-latency qualification"
            }
            Self::LiveSystemOnsets {
                assume_indeterminate_p: false,
            } => {
                "uncalibrated development constant-velocity fit from original unselected system P/S assessments; indeterminate onsets excluded; fixed depth assumed; calibrated uncertainty and source/host UTC accuracy unknown; actual same-process fit/publication clocks and monotonic leases; no picking accuracy, H2, warning or qualified latency"
            }
            Self::LiveSystemOnsets {
                assume_indeterminate_p: true,
            } => {
                "uncalibrated development constant-velocity fit from original unselected system assessments; explicit conditional P interpretation of indeterminate onsets retained, S remains S; fixed depth assumed; calibrated uncertainty and source/host UTC accuracy unknown; actual same-process fit/publication clocks and monotonic leases; no picking accuracy, H2, warning or qualified latency"
            }
        };
        if fitting.additional_depths_km.is_empty() {
            baseline.into()
        } else {
            baseline
                .replace(
                    "fixed depth assumed",
                    "bounded discrete depth search with uncalibrated depth",
                )
                .into()
        }
    }
}

struct InputProvenance {
    original_id: String,
    lineage: Vec<eew_protocol::LineageReference>,
    payload: serde_json::Value,
    expires_monotonic: Option<MonotonicTimestamp>,
}

impl InputProvenance {
    fn external(input: &HistoricalPhaseInput) -> Result<Self, BackendError> {
        let ExternalPhaseSupport::Ready {
            metadata_snapshot_sha256,
            metadata_epoch_sha256,
            ..
        } = input.support
        else {
            return Err(error("assigned phase lost metadata support"));
        };
        Ok(Self {
            expires_monotonic: None,
            original_id: input.observation.reference_id.to_hex(),
            lineage: [
                ("phase-file", input.raw_file_sha256),
                ("stationxml", metadata_snapshot_sha256),
                ("metadata-epoch", metadata_epoch_sha256),
            ]
            .into_iter()
            .map(|(prefix, hash)| {
                pinned_lineage(eew_protocol::LineageKind::ProviderObject, prefix, hash)
            })
            .collect::<Result<_, _>>()?,
            payload: serde_json::json!({
                "reference_id": input.observation.reference_id.to_hex(),
                "source": input.observation.source.canonical(),
                "provider": input.provider.as_ref(), "endpoint": input.endpoint.as_ref(),
                "arrival_utc": input.observation.arrival_utc,
                "phase": input.observation.detailed_phase,
                "raw_file_sha256": input.raw_file_sha256,
                "metadata_snapshot_sha256": metadata_snapshot_sha256,
                "metadata_epoch_sha256": metadata_epoch_sha256,
            }),
        })
    }
}

struct Run<'a> {
    magnitude: Option<magnitude::Inputs<'a>>,
    regional_magnitude: Option<magnitude::RegionalWaveforms>,
    magnitude_windows: &'a [crate::station_motion::MagnitudeWaveformWindow],
    magnitude_records: BTreeMap<u64, eew_products::local_magnitude::SourceMagnitudeObservation>,
    pending_magnitudes: BTreeMap<u64, eew_products::local_magnitude::SourceMagnitudeObservation>,
    magnitude_revisions: usize,
    magnitude_estimate_changes: usize,
    magnitude_station_result_changes: usize,
    magnitude_other_observation_changes: usize,
    config: HistoricalSourceConfig,
    descriptor: Option<&'a HistoricalSession>,
    producer: ProducerIdentity,
    evidence_class: String,
    actual_clock: Option<ClockReading>,
    config_hash: ContentHash,
    origin: UtcTimestamp,
    owner: EventLifecycleOwner,
    registered_events: Option<registered::Registered>,
    active: BTreeMap<u64, Track>,
    rays: BTreeMap<u64, Vec<eew_protocol::ProductEnvelope>>,
    observations: Vec<Observation>,
    inputs: BTreeMap<String, InputProvenance>,
    basis: SourceBasis,
    output: SourceRun,
}

fn utc_at(origin: UtcTimestamp, at: u64) -> Result<UtcTimestamp, BackendError> {
    let delta = i64::try_from(at).map_err(error)?;
    UtcTimestamp::from_unix_nanos(
        origin
            .unix_nanos()
            .checked_add(delta)
            .ok_or_else(|| error("time overflow"))?,
    )
    .map_err(error)
}

#[expect(
    clippy::cast_precision_loss,
    reason = "bounded replay/relative observation durations, no absolute epoch float conversion"
)]
fn seconds(nanos: u64) -> f64 {
    nanos as f64 / 1_000_000_000.0
}
#[expect(
    clippy::cast_precision_loss,
    reason = "source origin delta lies within bounded historical window plus bounded model travel"
)]
fn relative_origin(value: UtcTimestamp, origin: UtcTimestamp) -> f64 {
    (value.unix_nanos() - origin.unix_nanos()) as f64 / 1_000_000_000.0
}

fn evidence(fit: &LocatedHypothesis) -> Result<Vec<ContentHash>, BackendError> {
    fit.observation_ids
        .iter()
        .map(|id| ContentHash::from_hex(id).map_err(error))
        .collect()
}

fn pinned_lineage(
    kind: eew_protocol::LineageKind,
    prefix: &str,
    hash: ContentHash,
) -> Result<eew_protocol::LineageReference, BackendError> {
    let mut reference = crate::scenario::lineage(kind, &format!("{prefix}.{}", hash.to_hex()))?;
    reference.sha256 = Some(eew_protocol::Sha256Hex::parse(&hash.to_hex()).map_err(error)?);
    Ok(reference)
}

impl<'a> Run<'a> {
    fn associate_current(
        &self,
        fitting: &SourceConfig,
        deadline: Option<Instant>,
    ) -> Result<eew_source::AssociationResult, eew_source::SourceError> {
        let previous =
            if fitting.search_strategy == eew_source::SearchStrategy::RevalidatePreviousFitsV1 {
                self.active.values().map(|track| &track.fit).collect()
            } else {
                Vec::new()
            };
        eew_source::associate_with_evaluation_budget_detail(
            &self.observations,
            fitting,
            &previous,
            deadline,
        )
    }

    fn new(
        config: &'a HistoricalSourceConfig,
        descriptor: &'a HistoricalSession,
        producer: &'a ProducerIdentity,
        authority: ContentHash,
        config_hash: ContentHash,
        basis: SourceBasis,
    ) -> Result<Self, BackendError> {
        let evidence_class = match descriptor.evidence_class.as_str() {
            "synthetic_fault_injection" => EvidenceClass::SyntheticFaultInjection,
            _ => EvidenceClass::HistoricalScientificReplay,
        };
        let mut run = Self::new_base(
            config,
            producer,
            authority,
            config_hash,
            basis,
            UtcTimestamp::from_unix_nanos(descriptor.start_unix_nanos).map_err(error)?,
            evidence_class,
        )?;
        run.descriptor = Some(descriptor);
        run.evidence_class = descriptor.evidence_class.clone();
        Ok(run)
    }

    fn new_base(
        config: &HistoricalSourceConfig,
        producer: &ProducerIdentity,
        authority: ContentHash,
        config_hash: ContentHash,
        basis: SourceBasis,
        origin: UtcTimestamp,
        evidence_class: EvidenceClass,
    ) -> Result<Self, BackendError> {
        Ok(Self {
            magnitude: None,
            regional_magnitude: None,
            magnitude_windows: &[],
            magnitude_records: BTreeMap::new(),
            pending_magnitudes: BTreeMap::new(),
            magnitude_revisions: 0,
            magnitude_estimate_changes: 0,
            magnitude_station_result_changes: 0,
            magnitude_other_observation_changes: 0,
            config: config.clone(),
            descriptor: None,
            producer: producer.clone(),
            evidence_class: serde_json::to_value(evidence_class)
                .map_err(error)?
                .as_str()
                .ok_or_else(|| error("source evidence class"))?
                .to_owned(),
            actual_clock: None,
            config_hash,
            basis,
            origin,
            owner: EventLifecycleOwner::new(
                authority,
                config_hash,
                evidence_class,
                EventLifecycleLimits::new(
                    EVENT_CAPACITY,
                    EVENT_EVIDENCE_CAPACITY,
                    EVENT_LINEAGE_CAPACITY,
                )
                .map_err(error)?,
            ),
            registered_events: None,
            active: BTreeMap::new(),
            rays: BTreeMap::new(),
            observations: Vec::new(),
            inputs: BTreeMap::new(),
            output: SourceRun {
                scheduled: Vec::new(),
                summary: SourceRunSummary {
                    enabled: true,
                    qualification: Some(basis.qualification(&config.fitting).into_owned()),
                    configuration_sha256: Some(config_hash.to_hex()),
                    ..SourceRunSummary::default()
                },
            },
        })
    }
    fn enable_magnitude(&mut self, detection: &'a dyn crate::detection::SourceDetections) {
        self.magnitude_windows = detection.magnitude_windows();
        self.magnitude = Some(magnitude::Inputs::new(self.magnitude_windows));
    }
    fn revise_magnitudes(&mut self, at: u64) -> Result<(), BackendError> {
        let mut regional = self
            .regional_magnitude
            .as_ref()
            .map(magnitude::RegionalWaveforms::inputs);
        if self.active.is_empty() || (self.magnitude.is_none() && regional.is_none()) {
            return Ok(());
        }
        let (timeline, magnitude_at) = magnitude_timeline(self.descriptor, self.actual_clock, at)?;
        let mut changes = Vec::new();
        for (&sequence, track) in &self.active {
            let source_id = format!(
                "event.{}.{}.source",
                track.record.identity.event_id.authority_sha256.to_hex(),
                sequence
            );
            let revision = u32::try_from(track.record.identity.revision).map_err(error)?;
            let candidate = magnitude::estimate(
                self.magnitude.as_mut(),
                regional.as_mut(),
                magnitude::Request {
                    timeline,
                    fit: &track.fit,
                    observations: &self.observations,
                    geometry_supported: track.fit.azimuthal_gap_degrees < 270.0
                        && !track.fit.near_scope_boundary,
                    velocity_p: self.config.fitting.model.velocity(Phase::P),
                    source_id: &source_id,
                    revision,
                    at: magnitude_at,
                },
            )?;
            let mut old = self
                .magnitude_records
                .get(&sequence)
                .cloned()
                .ok_or_else(|| error("source lacks magnitude state"))?;
            old.available_at_unix_nanos = candidate.available_at_unix_nanos;
            if old != candidate {
                let cause = magnitude::revision_cause(&old, &candidate);
                if self.actual_clock.is_none()
                    || cause != magnitude::RevisionCause::OtherObservation
                {
                    changes.push((sequence, candidate, cause));
                }
            }
        }
        for (sequence, mut candidate, cause) in changes {
            if self.actual_clock.is_none() {
                self.magnitude_revisions += 1;
                match cause {
                    magnitude::RevisionCause::Estimate => self.magnitude_estimate_changes += 1,
                    magnitude::RevisionCause::StationResult => {
                        self.magnitude_station_result_changes += 1;
                    }
                    magnitude::RevisionCause::OtherObservation => {
                        self.magnitude_other_observation_changes += 1;
                    }
                }
            }
            if self.magnitude_revisions > self.config.maximum_updates {
                return Err(error(format!(
                    "magnitude revision capacity exceeded; no prefix adopted; \
                     at_ns={at}; attempted_revisions={}; maximum_updates={}; \
                     estimate_changes={}; station_result_changes={}; other_observation_changes={}",
                    self.magnitude_revisions,
                    self.config.maximum_updates,
                    self.magnitude_estimate_changes,
                    self.magnitude_station_result_changes,
                    self.magnitude_other_observation_changes,
                )));
            }
            let track = &self.active[&sequence];
            let fit = track.fit.clone();
            let created = track.created_s;
            let lease = track
                .record
                .expires_at_monotonic
                .nanos()
                .checked_sub(magnitude_at)
                .ok_or_else(|| error("magnitude attempted to renew expired source"))?;
            let records = self.apply_event(
                EventLifecycleCommand::Revise {
                    expected: track.record.identity,
                    evidence_refs: evidence(&fit)?,
                    lease: DurationNanos::from_nanos(lease),
                },
                at,
            )?;
            for record in records {
                candidate.source_revision =
                    u32::try_from(record.identity.revision).map_err(error)?;
                let _old = self.pending_magnitudes.insert(sequence, candidate.clone());
                self.publish(record, fit.clone(), created, at)?;
                self.output.summary.revisions += 1;
            }
        }
        Ok(())
    }
    fn apply_event(
        &mut self,
        command: EventLifecycleCommand,
        at: u64,
    ) -> Result<Vec<EventLifecycleRecord>, BackendError> {
        let clock = self.clock(at)?;
        self.apply_event_with_clock(command, &clock)
    }

    fn apply_event_with_clock(
        &mut self,
        command: EventLifecycleCommand,
        clock: &dyn Clock,
    ) -> Result<Vec<EventLifecycleRecord>, BackendError> {
        if let Some(registered) = &mut self.registered_events {
            return registered.apply(command, clock, &mut self.owner);
        }
        self.owner.apply(command, clock).map_err(error)
    }

    fn clock(&self, at: u64) -> Result<ManualClock, BackendError> {
        if let Some(actual) = self.actual_clock {
            return Ok(ManualClock::new(actual.utc, actual.monotonic));
        }
        Ok(ManualClock::new(
            ServerReceiptTimestamp::new(utc_at(self.origin, at)?),
            MonotonicTimestamp::from_nanos(at),
        ))
    }

    fn publication_time(&self, at: u64) -> Result<UtcTimestamp, BackendError> {
        self.actual_clock
            .map_or_else(|| utc_at(self.origin, at), |actual| Ok(actual.utc.utc()))
    }

    fn publication_expiry(
        &self,
        record: &EventLifecycleRecord,
        fit: &LocatedHypothesis,
    ) -> Result<UtcTimestamp, BackendError> {
        let Some(actual) = self.actual_clock else {
            return utc_at(self.origin, record.expires_at_monotonic.nanos());
        };
        let remaining = if record.state.is_terminal() {
            0
        } else {
            fit.observation_ids
                .iter()
                .filter_map(|id| self.inputs.get(id)?.expires_monotonic)
                .fold(record.expires_at_monotonic, MonotonicTimestamp::min)
                .nanos()
                .checked_sub(actual.monotonic.nanos())
                .ok_or_else(|| error("live source lease already elapsed"))?
        };
        UtcTimestamp::from_unix_nanos(
            actual
                .utc
                .utc()
                .unix_nanos()
                .checked_add(i64::try_from(remaining).map_err(error)?)
                .ok_or_else(|| error("source presentation expiry overflow"))?,
        )
        .map_err(error)
    }

    fn publish(
        &mut self,
        record: EventLifecycleRecord,
        fit: LocatedHypothesis,
        created_s: f64,
        at: u64,
    ) -> Result<(), BackendError> {
        let output_start = self.output.scheduled.len();
        let revision = u32::try_from(record.identity.revision).map_err(error)?;
        let id = format!(
            "event.{}.{}",
            record.identity.event_id.authority_sha256.to_hex(),
            record.identity.event_id.sequence
        );
        let time = ProtocolTimestamp::from_utc(self.publication_time(at)?);
        let expiry = ProtocolTimestamp::from_utc(self.publication_expiry(&record, &fit)?);
        let lifecycle = match record.state {
            EventLifecycleState::Expired => LifecycleState::Expired,
            EventLifecycleState::Cancelled
            | EventLifecycleState::Superseded
            | EventLifecycleState::Retired => LifecycleState::Cancelled,
            _ => LifecycleState::Growing,
        };
        let protocol_lifecycle = if record.state == EventLifecycleState::Expired {
            Lifecycle::Expired
        } else if record.state.is_terminal() {
            Lifecycle::Cancelled
        } else {
            Lifecycle::Active
        };
        let operation = match protocol_lifecycle {
            Lifecycle::Expired => Operation::Expire,
            Lifecycle::Cancelled => Operation::Cancel,
            _ => Operation::Upsert,
        };
        let has_magnitude = self.magnitude.is_some() || self.regional_magnitude.is_some();
        let reuse_rays = has_magnitude
            && !record.state.is_terminal()
            && self
                .active
                .get(&record.identity.event_id.sequence)
                .is_some_and(|old| {
                    old.fit.hypocenter == fit.hypocenter
                        && old.fit.origin_utc == fit.origin_utc
                        && (old.fit.azimuthal_gap_degrees < 270.0 && !old.fit.near_scope_boundary)
                            == (fit.azimuthal_gap_degrees < 270.0 && !fit.near_scope_boundary)
                });
        let old_rays = self
            .rays
            .remove(&record.identity.event_id.sequence)
            .unwrap_or_default();
        let mut retained_rays = Vec::new();
        for mut old_ray in old_rays {
            if reuse_rays {
                retained_rays.push(old_ray);
                continue;
            }

            old_ray.revision = old_ray
                .revision
                .next()
                .ok_or_else(|| error("arrival revision overflow"))?;
            old_ray.lifecycle = if protocol_lifecycle == Lifecycle::Expired {
                Lifecycle::Expired
            } else {
                Lifecycle::Cancelled
            };
            old_ray.effective_utc = time;
            old_ray.status_reason =
                Some("source revision superseded, withdrawn or expired".to_owned());
            self.output.scheduled.push(ScheduledProduct {
                at_ns: at,
                operation: if old_ray.lifecycle == Lifecycle::Expired {
                    Operation::Expire
                } else {
                    Operation::Cancel
                },
                envelope: old_ray,
            });
        }
        let mut lineage = vec![pinned_lineage(
            eew_protocol::LineageKind::Configuration,
            "source-consumed-config",
            self.config_hash,
        )?];
        let mut provenance = Vec::new();
        let mut assigned_ids = Vec::new();
        for observation_id in &fit.observation_ids {
            let input = self
                .inputs
                .get(observation_id)
                .ok_or_else(|| error("missing original phase lineage"))?;
            lineage.extend(input.lineage.clone());
            provenance.push(input.payload.clone());
            assigned_ids.push(input.original_id.clone());
        }
        lineage.sort_by(|a, b| a.id.cmp(&b.id));
        lineage.dedup();
        let qualification = self.basis.qualification(&self.config.fitting);
        let hypothesis_payload = serde_json::json!({
            "schema_version": "eew.product.event-hypothesis/1", "hypothesis_id": id,
            "created_time_s": created_s, "lifecycle": lifecycle, "revisions": [revision],
            "assigned_pick_ids": assigned_ids,
            "observation_basis": self.basis.label(),
            "event_lifecycle": record, "input_provenance": provenance,
            "residual_seconds": fit.residual_seconds, "rms_seconds": fit.rms_seconds,
            "distinct_stations": fit.distinct_stations, "azimuthal_gap_degrees": fit.azimuthal_gap_degrees,
            "near_scope_boundary": fit.near_scope_boundary, "search_scale_km": fit.search_scale_km,
            "cancelled_reason": if record.state.is_terminal() { Some("withdrawn or expired under declared development lifecycle") } else { None },
            "probability": null, "qualification": qualification
        });
        let mut hypothesis = crate::scenario::envelope(
            &self.producer,
            time,
            &format!("{id}.hypothesis"),
            ProductKind::EventHypothesis,
            "eew.product.event-hypothesis/1",
            Revision::new(u64::from(revision)).map_err(error)?,
            protocol_lifecycle,
            lineage.clone(),
            hypothesis_payload,
        )?;
        hypothesis.expiry_utc = Some(expiry);
        if record.state.is_terminal() {
            hypothesis.status_reason =
                Some("development hypothesis withdrawn or expired".to_owned());
        }
        self.output.scheduled.push(ScheduledProduct {
            at_ns: at,
            operation,
            envelope: hypothesis,
        });
        let geometry_supported = fit.azimuthal_gap_degrees < 270.0 && !fit.near_scope_boundary;
        let sequence = record.identity.event_id.sequence;
        let magnitude = if has_magnitude {
            let mut value = if record.state.is_terminal() {
                self.magnitude_records
                    .get(&sequence)
                    .cloned()
                    .ok_or_else(|| error("terminal magnitude has no prior revision"))?
            } else if let Some(value) = self.pending_magnitudes.remove(&sequence) {
                value
            } else {
                let mut regional = self
                    .regional_magnitude
                    .as_ref()
                    .map(magnitude::RegionalWaveforms::inputs);
                let (timeline, magnitude_at) =
                    magnitude_timeline(self.descriptor, self.actual_clock, at)?;
                magnitude::estimate(
                    self.magnitude.as_mut(),
                    regional.as_mut(),
                    magnitude::Request {
                        timeline,
                        fit: &fit,
                        observations: &self.observations,
                        geometry_supported,
                        velocity_p: self.config.fitting.model.velocity(Phase::P),
                        source_id: &format!("{id}.source"),
                        revision,
                        at: magnitude_at,
                    },
                )?
            };
            value.source_revision = revision;
            value.available_at_unix_nanos = time.utc().unix_nanos();
            if self.actual_clock.is_some() && record.state.is_terminal() {
                self.magnitude_records.remove(&sequence);
            } else {
                self.magnitude_records.insert(sequence, value.clone());
            }
            Some(value)
        } else {
            None
        };
        let source = SourceRevisionV2 {
            live_timing: None,
            schema_version: SourceRevisionV2::SCHEMA.to_owned(),
            product_id: format!("{id}.source"),
            revision,
            geometry: if geometry_supported {
                SourceGeometry::PointSource {
                    hypocenter: fit.hypocenter,
                }
            } else {
                SourceGeometry::UnknownTentative
            },
            effective_time_s: if self.actual_clock.is_some() {
                relative_origin(time.utc(), self.origin)
            } else {
                seconds(at)
            },
            generated_time_s: if self.actual_clock.is_some() {
                relative_origin(time.utc(), self.origin)
            } else {
                seconds(at)
            },
            origin_time: OriginTimeEstimate {
                nominal_s: relative_origin(fit.origin_utc, self.origin),
                earliest_s: None,
                latest_s: None,
            },
            horizontal_uncertainty_km: None,
            depth_uncertainty_km: None,
            magnitude: magnitude
                .as_ref()
                .map(|m| m.estimate.clone())
                .unwrap_or(MagnitudeEstimate::Unavailable),
            lifecycle,
            evidence_class: self.evidence_class.clone(),
            supersedes_revision: record
                .supersedes_revision
                .map(u32::try_from)
                .transpose()
                .map_err(error)?,
            expiry_time_s: Some(if self.actual_clock.is_some() {
                relative_origin(expiry.utc(), self.origin)
            } else {
                seconds(record.expires_at_monotonic.nanos())
            }),
            model_hashes: {
                let mut models = vec![(
                    "development-consumed-config/1".to_owned(),
                    self.config_hash.to_hex(),
                )];
                if magnitude.is_some() {
                    models.extend([
                        (
                            eew_products::local_magnitude::LOCAL_MAGNITUDE_ID.to_owned(),
                            eew_products::local_magnitude::LOCAL_MAGNITUDE_COEFFICIENT_SHA256
                                .to_owned(),
                        ),
                        (
                            eew_core::WOOD_ANDERSON_ID.to_owned(),
                            eew_core::WoodAndersonObserver::kernel_identity().to_hex(),
                        ),
                    ]);
                }
                models
            },
            input_observation_ids: assigned_ids,
            qualification: if magnitude.is_some() {
                format!(
                    "{}; {}",
                    qualification,
                    eew_products::local_magnitude::QUALIFICATION
                )
            } else {
                qualification.into_owned()
            },
        };
        source.validate().map_err(error)?;
        let payload = serde_json::to_value(&source).map_err(error)?;
        let source_payload_hash = ContentHash::from_bytes(
            Sha256::digest(serde_json::to_vec(&payload).map_err(error)?).into(),
        );
        let mut envelope = crate::scenario::envelope(
            &self.producer,
            time,
            &source.product_id,
            ProductKind::SourceRevision,
            SourceRevisionV2::SCHEMA,
            Revision::new(u64::from(revision)).map_err(error)?,
            protocol_lifecycle,
            lineage,
            payload,
        )?;
        envelope.expiry_utc = Some(expiry);
        if record.state.is_terminal() {
            envelope.status_reason = Some("development source withdrawn or expired".to_owned());
        }
        let source_product = ScheduledProduct {
            at_ns: at,
            operation,
            envelope,
        };
        let predictions = if let Some(config) = &self.config.ground_motion {
            prediction::children(
                &source_product,
                config,
                &source,
                &self.config.fitting.grid,
                self.config.intensity.as_ref(),
            )?
        } else {
            Vec::new()
        };
        self.output.scheduled.push(source_product);
        self.output.scheduled.extend(predictions);
        if let Some(magnitude) = magnitude {
            let mut producer = self.producer.clone();
            producer.component = "eew-backend/development-local-magnitude".to_owned();
            let mut source_reference = crate::scenario::lineage(
                eew_protocol::LineageKind::Product,
                &format!("{}:{revision}", source.product_id),
            )?;
            source_reference.sha256 =
                Some(eew_protocol::Sha256Hex::parse(&source_payload_hash.to_hex()).map_err(error)?);
            let mut child = crate::scenario::envelope(
                &producer,
                time,
                &magnitude.product_id,
                ProductKind::SourceRevision,
                eew_products::local_magnitude::SOURCE_MAGNITUDE_SCHEMA,
                Revision::new(u64::from(revision)).map_err(error)?,
                protocol_lifecycle,
                vec![
                    source_reference,
                    pinned_lineage(
                        eew_protocol::LineageKind::Model,
                        eew_products::local_magnitude::LOCAL_MAGNITUDE_ID,
                        ContentHash::from_hex(
                            eew_products::local_magnitude::LOCAL_MAGNITUDE_COEFFICIENT_SHA256,
                        )
                        .map_err(error)?,
                    )?,
                ],
                serde_json::to_value(&magnitude).map_err(error)?,
            )?;
            child.expiry_utc = Some(expiry);
            if record.state.is_terminal() {
                child.status_reason = Some("development source withdrawn or expired".to_owned());
            }
            child.validate().map_err(error)?;
            self.output.scheduled.push(ScheduledProduct {
                at_ns: at,
                operation,
                envelope: child,
            });
        }
        let mut rays = Vec::new();
        if reuse_rays {
            for mut ray in retained_rays {
                ray.revision = ray
                    .revision
                    .next()
                    .ok_or_else(|| error("arrival revision overflow"))?;
                ray.created_utc = time;
                ray.effective_utc = time;
                ray.expiry_utc = Some(expiry);
                ray.payload["source_revision_id"] =
                    serde_json::json!(format!("{}:{revision}", source.product_id));
                if let Some(reference) = ray.lineage.first_mut() {
                    *reference = crate::scenario::lineage(
                        eew_protocol::LineageKind::Product,
                        &format!("{}:{revision}", source.product_id),
                    )?;
                }
                rays.push(ray.clone());
                self.output.scheduled.push(ScheduledProduct {
                    at_ns: at,
                    operation: Operation::Upsert,
                    envelope: ray,
                });
            }
        } else if geometry_supported && !record.state.is_terminal() {
            for phase in [Phase::P, Phase::S] {
                let product_id = format!("{id}.arrival.{}.{revision}", phase.label());
                let field = point_source_arrival_field(
                    ArrivalFieldRequest {
                        product_id: product_id.clone(),
                        source_revision_id: format!("{id}.source:{revision}"),
                        phase,
                        origin_time_s: source.origin_time.nominal_s,
                        model: &self.config.fitting.model,
                        grid: &self.config.fitting.grid,
                        evidence_class: self.evidence_class.clone(),
                    },
                    &fit.hypocenter,
                )
                .map_err(error)?;
                let mut payload = serde_json::to_value(field).map_err(error)?;
                payload["qualification"]=serde_json::Value::String("conditional on the development point estimate; declared velocity sensitivity only; source/clock uncertainty excluded; no calibrated arrival coverage or warning countdown".to_owned());
                let mut envelope = crate::scenario::envelope(
                    &self.producer,
                    time,
                    &product_id,
                    ProductKind::ArrivalField,
                    "eew.product.arrival-field/1",
                    Revision::FIRST,
                    Lifecycle::Active,
                    vec![
                        crate::scenario::lineage(
                            eew_protocol::LineageKind::Product,
                            &format!("{}:{revision}", source.product_id),
                        )?,
                        pinned_lineage(
                            eew_protocol::LineageKind::Configuration,
                            "source-consumed-config",
                            self.config_hash,
                        )?,
                    ],
                    payload,
                )?;
                envelope.expiry_utc = Some(expiry);
                rays.push(envelope.clone());
                self.output.scheduled.push(ScheduledProduct {
                    at_ns: at,
                    operation: Operation::Upsert,
                    envelope,
                });
            }
        }
        if self.descriptor.is_some_and(magnitude::enabled)
            && self.output.scheduled.len()
                > self
                    .descriptor
                    .ok_or_else(|| error("magnitude configuration missing"))?
                    .station_motion_development
                    .as_ref()
                    .ok_or_else(|| error("magnitude configuration missing"))?
                    .maximum_products
        {
            return Err(error(
                "complete source/magnitude run exceeded product capacity; no prefix adopted",
            ));
        }
        if !rays.is_empty() {
            self.rays.insert(record.identity.event_id.sequence, rays);
        }
        if record.state.is_terminal() {
            self.active.remove(&record.identity.event_id.sequence);
        } else {
            self.active.insert(
                record.identity.event_id.sequence,
                Track {
                    record,
                    fit,
                    created_s,
                },
            );
        }
        if let Some(clock) = self.actual_clock {
            for product in &mut self.output.scheduled[output_start..] {
                product.envelope.payload["live_publication_started"] =
                    serde_json::to_value(clock).map_err(error)?;
            }
        }
        Ok(())
    }

    fn expire_through(&mut self, at: u64) -> Result<(), BackendError> {
        while let Some(deadline) = self
            .active
            .values()
            .map(|track| track.record.expires_at_monotonic.nanos())
            .min()
            .filter(|deadline| {
                *deadline
                    <= self
                        .actual_clock
                        .map_or(at, |reading| reading.monotonic.nanos())
            })
        {
            let records = self.apply_event(EventLifecycleCommand::ExpireDue, deadline)?;
            for record in records {
                let sequence = record.identity.event_id.sequence;
                let Some(track) = self.active.remove(&sequence) else {
                    return Err(error("expiry has no scientific track"));
                };
                let removed: BTreeSet<_> = track.fit.observation_ids.iter().collect();
                self.observations.retain(|obs| !removed.contains(&obs.id));
                self.publish(record, track.fit, track.created_s, deadline)?;
            }
        }
        Ok(())
    }

    fn revise(&mut self, fits: Vec<LocatedHypothesis>, at: u64) -> Result<(), BackendError> {
        let old: Vec<_> = self.active.keys().copied().collect();
        let mut used_old = BTreeSet::new();
        let mut used_new = BTreeSet::new();
        for seed in 0..fits.len() {
            if used_new.contains(&seed) {
                continue;
            }
            let mut children = BTreeSet::from([seed]);
            let mut parents = BTreeSet::new();
            loop {
                let before = (children.len(), parents.len());
                for &sequence in &old {
                    if used_old.contains(&sequence) {
                        continue;
                    }
                    let track = &self.active[&sequence];
                    if children.iter().any(|&index| {
                        fits[index]
                            .observation_ids
                            .iter()
                            .any(|id| track.fit.observation_ids.contains(id))
                    }) {
                        parents.insert(sequence);
                    }
                }
                for (index, fit) in fits.iter().enumerate() {
                    if parents.iter().any(|sequence| {
                        fit.observation_ids
                            .iter()
                            .any(|id| self.active[sequence].fit.observation_ids.contains(id))
                    }) {
                        children.insert(index);
                    }
                }
                if before == (children.len(), parents.len()) {
                    break;
                }
            }
            used_old.extend(parents.iter().copied());
            used_new.extend(children.iter().copied());
            let parent_refs: Vec<EventLifecycleRef> = parents
                .iter()
                .map(|sequence| self.active[sequence].record.identity)
                .collect();
            let seeds: Vec<EventBirth> = children
                .iter()
                .map(|&index| {
                    Ok(EventBirth {
                        evidence_refs: evidence(&fits[index])?,
                        lease: DurationNanos::from_nanos(self.config.event_lease_nanos),
                    })
                })
                .collect::<Result<_, BackendError>>()?;
            if parents.len() == 1 && children.len() == 1 {
                let sequence = *parents.first().ok_or_else(|| error("missing parent"))?;
                let index = *children.first().ok_or_else(|| error("missing child"))?;
                if self.active[&sequence].fit == fits[index] {
                    continue;
                }
                let created = self.active[&sequence].created_s;
                let records = self.apply_event(
                    EventLifecycleCommand::Revise {
                        expected: parent_refs[0],
                        evidence_refs: seeds[0].evidence_refs.clone(),
                        lease: seeds[0].lease,
                    },
                    at,
                )?;
                for record in records {
                    self.publish(record, fits[index].clone(), created, at)?;
                    self.output.summary.revisions += 1;
                }
            } else if parents.is_empty() {
                for (&index, seed) in children.iter().zip(seeds) {
                    let records = self.apply_event(EventLifecycleCommand::Birth(seed), at)?;
                    for record in records {
                        self.publish(record, fits[index].clone(), seconds(at), at)?;
                        self.output.summary.births += 1;
                    }
                }
            } else {
                if parents.len() > 1 && children.len() > 1 {
                    for reference in &parent_refs {
                        let track = self
                            .active
                            .remove(&reference.event_id.sequence)
                            .ok_or_else(|| error("missing reassociation parent"))?;
                        let records = self.apply_event(
                            EventLifecycleCommand::Transition {
                                expected: *reference,
                                state: EventLifecycleState::Cancelled,
                            },
                            at,
                        )?;
                        for record in records {
                            self.publish(record, track.fit.clone(), track.created_s, at)?;
                        }
                    }
                    for (&index, seed) in children.iter().zip(seeds) {
                        for record in self.apply_event(EventLifecycleCommand::Birth(seed), at)? {
                            self.publish(record, fits[index].clone(), seconds(at), at)?;
                            self.output.summary.births += 1;
                        }
                    }
                } else {
                    let kind = if parents.len() == 1 {
                        EventReplacementKind::Split
                    } else {
                        EventReplacementKind::Merge
                    };
                    let records = self.apply_event(
                        EventLifecycleCommand::Replace {
                            kind,
                            parents: parent_refs,
                            children: seeds,
                        },
                        at,
                    )?;
                    let mut next = children.iter();
                    for record in records {
                        if record.state.is_terminal() {
                            let track = self
                                .active
                                .remove(&record.identity.event_id.sequence)
                                .ok_or_else(|| error("replacement parent unavailable"))?;
                            self.publish(record, track.fit, track.created_s, at)?;
                        } else {
                            let index = *next
                                .next()
                                .ok_or_else(|| error("replacement child unavailable"))?;
                            self.publish(record, fits[index].clone(), seconds(at), at)?;
                            self.output.summary.births += 1;
                        }
                    }
                }
            }
        }
        for sequence in old.into_iter().filter(|id| !used_old.contains(id)) {
            let Some(track) = self.active.remove(&sequence) else {
                continue;
            };
            let records = self.apply_event(
                EventLifecycleCommand::Transition {
                    expected: track.record.identity,
                    state: EventLifecycleState::Cancelled,
                },
                at,
            )?;
            for record in records {
                self.publish(record, track.fit.clone(), track.created_s, at)?;
            }
        }
        Ok(())
    }
}

/// Prepare one deterministic historical timeline before backend adoption.
/// Failure returns no partial producer output or changed owner state.
pub fn run(
    producer: &ProducerIdentity,
    descriptor: &HistoricalSession,
    archive: &ArchiveRead,
) -> Result<SourceRun, BackendError> {
    run_impl(producer, descriptor, archive, None, &|| false)
}
/// Prepare external-phase sources with the actual waveform inputs consumed by
/// the detection run. Required for opt-in development waveform magnitude.
pub fn run_with_detection<'a>(
    producer: &'a ProducerIdentity,
    descriptor: &'a HistoricalSession,
    archive: &ArchiveRead,
    detection: &'a crate::detection::DetectionRun,
) -> Result<SourceRun, BackendError> {
    run_with_detection_cancellable(producer, descriptor, archive, detection, &|| false)
}
pub(crate) fn run_with_detection_cancellable<'a>(
    producer: &'a ProducerIdentity,
    descriptor: &'a HistoricalSession,
    archive: &ArchiveRead,
    detection: &'a impl crate::detection::SourceDetections,
    cancelled: &dyn Fn() -> bool,
) -> Result<SourceRun, BackendError> {
    run_impl(producer, descriptor, archive, Some(detection), cancelled)
}
fn run_impl<'a>(
    producer: &'a ProducerIdentity,
    descriptor: &'a HistoricalSession,
    archive: &ArchiveRead,
    detection: Option<&'a dyn crate::detection::SourceDetections>,
    cancelled: &dyn Fn() -> bool,
) -> Result<SourceRun, BackendError> {
    crate::preparation::checkpoint(cancelled)?;
    let Some(config) = descriptor.source_development.as_ref() else {
        return Ok(SourceRun::default());
    };
    config.validate().map_err(error)?;
    let config_hash =
        magnitude_configuration_hash(configuration_hash(config), descriptor, detection);
    let mut namespace = Sha256::new();
    namespace.update(b"eew-historical-source-authority/1\0");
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
    let mut ordered: Vec<_> = archive.external_phases().iter().collect();
    ordered.sort_by_key(|input| input.observation.reference_id);
    for input in &ordered {
        namespace.update(input.observation.reference_id.as_bytes());
        if let ExternalPhaseSupport::Ready {
            metadata_epoch_sha256,
            ..
        } = input.support
        {
            namespace.update(metadata_epoch_sha256.as_bytes());
        }
    }
    let authority = ContentHash::from_bytes(namespace.finalize().into());
    let mut state = Run::new(
        config,
        descriptor,
        producer,
        authority,
        config_hash,
        SourceBasis::ExternalReferences,
    )?;
    if magnitude::enabled(descriptor) {
        let detection = detection.ok_or_else(|| {
            error("local magnitude requires actual detector-input waveform frames")
        })?;
        state.enable_magnitude(detection);
    }
    let mut timeline: BTreeMap<u64, Vec<Observation>> = BTreeMap::new();
    for input in ordered {
        crate::preparation::checkpoint(cancelled)?;
        let ExternalPhaseSupport::Ready {
            station_position,
            elevation_meters,
            sensor_depth_meters,
            ..
        } = input.support
        else {
            state.output.summary.metadata_unavailable += 1;
            continue;
        };
        let phase = match input.observation.detailed_phase.as_str() {
            "P" => Phase::P,
            "S" => Phase::S,
            _ => {
                state.output.summary.unsupported_phase += 1;
                continue;
            }
        };
        let id = input.observation.reference_id.to_hex();
        if state.inputs.contains_key(&id) {
            state.output.summary.duplicate_references += 1;
            continue;
        }
        let available = input
            .observation
            .arrival_utc
            .unix_nanos()
            .checked_add(i64::try_from(config.availability_delay_nanos).map_err(error)?)
            .ok_or_else(|| error("modeled availability overflow"))?;
        if available >= descriptor.end_exclusive_unix_nanos {
            state.output.summary.availability_outside_session += 1;
            continue;
        }
        let at = u64::try_from(available - descriptor.start_unix_nanos).map_err(error)?;
        let receiver = GeoPoint::new(
            station_position.latitude_deg(),
            station_position.longitude_deg(),
            (sensor_depth_meters - elevation_meters) / 1000.0,
        )
        .map_err(error)?;
        state
            .inputs
            .insert(id.clone(), InputProvenance::external(input)?);
        timeline.entry(at).or_default().push(Observation {
            id,
            station_id: format!(
                "{}.{}",
                input.observation.network, input.observation.station
            ),
            onset_utc: input.observation.arrival_utc,
            phase,
            receiver,
        });
        state.output.summary.admitted_observations += 1;
    }
    execute_timeline(state, timeline, Instant::now(), cancelled)
}

fn execute_timeline(
    mut state: Run<'_>,
    timeline: BTreeMap<u64, Vec<Observation>>,
    started: Instant,
    cancelled: &dyn Fn() -> bool,
) -> Result<SourceRun, BackendError> {
    let config = state.config.clone();
    let origin = state.origin;
    if timeline.len() > config.maximum_updates {
        return Err(error("historical update capacity exceeded"));
    }
    let mut timeline = timeline;
    if state.magnitude.is_some() {
        let end = u64::try_from(
            state
                .descriptor
                .ok_or_else(|| error("historical descriptor missing"))?
                .end_exclusive_unix_nanos
                - state.origin.unix_nanos(),
        )
        .map_err(error)?;
        let expiry = u64::try_from(
            state
                .descriptor
                .ok_or_else(|| error("magnitude descriptor missing"))?
                .station_motion_development
                .as_ref()
                .ok_or_else(|| error("magnitude missing configuration"))?
                .expiry_nanos,
        )
        .map_err(error)?;
        for window in state.magnitude_windows {
            if window.at_ns < end {
                let _slot = timeline.entry(window.at_ns).or_default();
            }
            if let Some(deadline) = window.at_ns.checked_add(expiry).filter(|t| *t < end) {
                let _slot = timeline.entry(deadline).or_default();
            }
        }
    }
    let mut out_of_scope = BTreeSet::new();
    for (at, mut observations) in timeline {
        crate::preparation::checkpoint(cancelled)?;
        if started.elapsed() > Duration::from_secs(60) {
            return Err(error("historical source preparation deadline exceeded"));
        }
        state.expire_through(at)?;
        if observations.is_empty() {
            state.revise_magnitudes(at)?;
            continue;
        }
        let earliest = utc_at(origin, at)?
            .unix_nanos()
            .saturating_sub(i64::try_from(config.observation_window_nanos).map_err(error)?);
        let previous = state.observations.len();
        state
            .observations
            .retain(|obs| obs.onset_utc.unix_nanos() >= earliest);
        state.output.summary.observations_evicted += previous - state.observations.len();
        observations.sort_by(|a, b| a.id.cmp(&b.id));
        state.observations.extend(observations);
        if state.observations.len() > config.fitting.maximum_observations {
            return Err(error("source observation capacity exceeded"));
        }
        let deadline = if config.fitting.search_strategy
            == eew_source::SearchStrategy::RevalidatePreviousFitsV1
        {
            Some(
                started
                    .checked_add(Duration::from_secs(60))
                    .ok_or_else(|| error("historical source preparation deadline overflow"))?,
            )
        } else {
            None
        };
        let result = state
            .associate_current(&config.fitting, deadline)
            .map_err(error)?;
        state.output.summary.evaluations = state
            .output
            .summary
            .evaluations
            .checked_add(result.evaluations)
            .ok_or_else(|| error("work counter overflow"))?;
        if state.output.summary.evaluations > config.maximum_total_evaluations {
            return Err(error("total source work capacity exceeded"));
        }
        out_of_scope.extend(result.out_of_scope_ids);
        state.revise(result.hypotheses, at)?;
        state.revise_magnitudes(at)?;
        state.output.summary.updates += 1;
    }
    let end = u64::try_from(
        state
            .descriptor
            .ok_or_else(|| error("historical descriptor missing"))?
            .end_exclusive_unix_nanos
            - state.origin.unix_nanos(),
    )
    .map_err(error)?;
    state.expire_through(end)?;
    if started.elapsed() > Duration::from_secs(60) {
        return Err(error("historical source preparation deadline exceeded"));
    }
    state.output.summary.out_of_scope_observations = out_of_scope.len();
    state.output.scheduled.sort_by_key(|product| product.at_ns);
    Ok(state.output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn interpreted_hash_preserves_legacy_and_binds_opt_in_search()
    -> Result<(), Box<dyn std::error::Error>> {
        let original = serde_json::json!({
            "fitting": {
                "model": {"model_id":"authored","p_velocity_km_s":6.0,"s_velocity_km_s":3.5,"fractional_uncertainty":0.1},
                "grid": {"grid_id":"authored","crs":"EPSG:4326","min_latitude_deg":34.0,"max_latitude_deg":36.0,"min_longitude_deg":-119.0,"max_longitude_deg":-117.0,"rows":5,"columns":5},
                "fixed_depth_km":10.0,"residual_tolerance_s":0.3,"minimum_stations":4,
                "maximum_hypotheses":4,"maximum_observations":64,"maximum_distance_km":200.0,
                "refinement_rounds":1,"maximum_evaluations":100_000
            },
            "availability_delay_nanos":0,"observation_window_nanos":30_000_000_000_u64,
            "event_lease_nanos":10_000_000_000_u64,"maximum_updates":64,
            "maximum_total_evaluations":1_000_000
        });
        let mut config: HistoricalSourceConfig = serde_json::from_value(original.clone())?;
        config.validate()?;
        assert_eq!(serde_json::to_value(&config)?, original);
        // Original /1 domain and the declared numeric bit sequence, calculated
        // independently with SHA-256 and little-endian u64/f64 encodings.
        let legacy = configuration_hash(&config);
        assert_eq!(
            legacy.to_hex(),
            "e1329772ae2bf490096d0b4ca1d81fb6e5e00b10d7d1ceab784b17425762d86b"
        );
        config.fitting.search_strategy = eew_source::SearchStrategy::RefineSeedBeamV1;
        assert_ne!(configuration_hash(&config), legacy);
        let bytes = serde_json::to_vec(&config)?;
        let restored: HistoricalSourceConfig = serde_json::from_slice(&bytes)?;
        assert_eq!(restored, config);
        assert_eq!(configuration_hash(&restored), configuration_hash(&config));
        config.fitting.search_strategy = eew_source::SearchStrategy::CoarseConsensusV1;
        assert_eq!(configuration_hash(&config), legacy);
        assert_eq!(serde_json::to_value(&config)?, original);
        config.fitting.additional_depths_km = vec![5.0, 20.0];
        let with_depths = configuration_hash(&config);
        assert_ne!(with_depths, legacy);
        let restored: HistoricalSourceConfig =
            serde_json::from_value(serde_json::to_value(&config)?)?;
        assert_eq!(configuration_hash(&restored), with_depths);
        config.fitting.additional_depths_km.reverse();
        assert_ne!(configuration_hash(&config), with_depths);
        config.fitting.additional_depths_km[1] = 4.0;
        assert_ne!(configuration_hash(&config), with_depths);
        config.fitting.additional_depths_km.clear();
        assert_eq!(configuration_hash(&config), legacy);
        config.fitting.search_strategy = eew_source::SearchStrategy::RevalidatePreviousFitsV1;
        assert_ne!(configuration_hash(&config), legacy);
        let restored: HistoricalSourceConfig =
            serde_json::from_value(serde_json::to_value(&config)?)?;
        assert_eq!(configuration_hash(&restored), configuration_hash(&config));
        Ok(())
    }

    #[test]
    fn assignment_overlap_drives_split_merge_cancel_and_expiry_without_resurrection()
    -> Result<(), Box<dyn std::error::Error>> {
        let point = GeoPoint::new(35.0, -118.0, 10.0)?;
        let config = HistoricalSourceConfig {
            ground_motion: None,
            intensity: None,
            fitting: SourceConfig {
                model: eew_products::arrival::VelocityModel::new("authored", 6.0, 3.5, 0.1)?,
                grid: eew_products::grid::Grid::new("authored", 34.0, 36.0, -119.0, -117.0, 5, 5)?,
                fixed_depth_km: 10.0,
                additional_depths_km: Vec::new(),
                residual_tolerance_s: 0.3,
                minimum_stations: 4,
                maximum_hypotheses: 4,
                maximum_observations: 64,
                maximum_distance_km: 200.0,
                refinement_rounds: 1,
                maximum_evaluations: 100_000,
                search_strategy: eew_source::SearchStrategy::CoarseConsensusV1,
            },
            availability_delay_nanos: 0,
            observation_window_nanos: 30_000_000_000,
            event_lease_nanos: 10_000_000_000,
            maximum_updates: 64,
            maximum_total_evaluations: 1_000_000,
        };
        let descriptor = HistoricalSession {
            schema_version: crate::historical::HISTORICAL_SESSION_SCHEMA_V4.to_owned(),
            metadata_parser_identity: None,
            station_motion_development: None,
            system_source_development: None,
            station_processing: None,
            source_development: Some(config.clone()),
            session_id: "authored.owner".to_owned(),
            evidence_class: "synthetic_fault_injection".to_owned(),
            provider: "authored".to_owned(),
            endpoint: "authored".to_owned(),
            start_unix_nanos: 1_484_006_400_000_000_000,
            end_exclusive_unix_nanos: 1_484_006_430_000_000_000,
            channels: Vec::new(),
            files: Vec::new(),
            expected_stream_registry: None,
            external_reference: None,
            metadata_source_url: None,
        };
        let producer = ProducerIdentity {
            component: "authored".to_owned(),
            build: eew_protocol::BuildIdentity {
                build_id: crate::identity("build.authored")?,
                commit_sha: "0".repeat(40),
                version: "test".to_owned(),
                target: "test".to_owned(),
                dirty: false,
            },
            configuration_sha256: eew_protocol::Sha256Hex::parse(&"0".repeat(64))?,
        };
        let mut text = "700001 eq l 2017/1/10,00:00:00.000 0 0 10 1 l 1\n".to_owned();
        for i in 0..8 {
            text.push_str(&format!("CI STA{i} HHZ 00 35 -118 0 P c. i 0.8 3 4.0\n"));
        }
        let phases = eew_ingest::stp_phase::parse_stp_phase(text.as_bytes())?;
        let event = Arc::new(phases.event);
        let inputs: Vec<_> = phases
            .observations
            .into_iter()
            .map(|observation| HistoricalPhaseInput {
                provider: Arc::from("authored"),
                endpoint: Arc::from("authored"),
                raw_file_sha256: phases.raw_sha256,
                event: Arc::clone(&event),
                observation,
                catalog_difference: None,
                support: ExternalPhaseSupport::Ready {
                    metadata_snapshot_sha256: ContentHash::from_bytes([1; 32]),
                    metadata_epoch_sha256: ContentHash::from_bytes([2; 32]),
                    station_position: point,
                    elevation_meters: 0.0,
                    sensor_depth_meters: 0.0,
                },
            })
            .collect();
        let ids: Vec<_> = inputs
            .iter()
            .map(|input| input.observation.reference_id.to_hex())
            .collect();
        let fit = |indices: &[usize]| LocatedHypothesis {
            hypocenter: point,
            origin_utc: event.origin_utc,
            observation_ids: indices.iter().map(|&i| ids[i].clone()).collect(),
            residual_seconds: indices.iter().map(|&i| (ids[i].clone(), 0.0)).collect(),
            distinct_stations: indices.len(),
            rms_seconds: 0.0,
            azimuthal_gap_degrees: 90.0,
            near_scope_boundary: false,
            search_scale_km: 1.0,
        };
        let hash = configuration_hash(&config);
        let mut run = Run::new(
            &config,
            &descriptor,
            &producer,
            hash,
            hash,
            SourceBasis::ExternalReferences,
        )?;
        run.inputs = inputs
            .iter()
            .map(|input| {
                Ok((
                    input.observation.reference_id.to_hex(),
                    InputProvenance::external(input)?,
                ))
            })
            .collect::<Result<_, BackendError>>()?;
        run.revise(vec![fit(&[0, 1, 2, 3, 4, 5, 6, 7])], 1_000_000_000)?;
        // Authored full Mw exercises the actual child publisher; the normal
        // historical run keeps its unavailable/native magnitude unchanged.
        let mut authored = run
            .output
            .scheduled
            .iter()
            .find(|p| p.envelope.payload_schema_version == SourceRevisionV2::SCHEMA)
            .ok_or("source parent")?
            .clone();
        let mut authored_source: SourceRevisionV2 =
            serde_json::from_value(authored.envelope.payload.clone())?;
        authored_source.magnitude = MagnitudeEstimate::ProvisionalUncalibrated {
            value: 6.0,
            scale: "Mw".to_owned(),
            uncertainty: None,
        };
        authored_source.qualification =
            "authored Mw publisher test; no natural inference".to_owned();
        authored.envelope.payload = serde_json::to_value(&authored_source)?;
        let prediction_config: eew_products::source_prediction::FieldRequest =
            serde_json::from_value(serde_json::json!({
                "model_id": eew_products::source_prediction::MODEL_ID,"grid": config.fitting.grid,
                "region": "western_north_america_active_shallow_crust","fault_style": "unspecified",
                "distance_basis": "point_surface_projection_scenario","reference_site": {"vs30_mps":760.0,"label":"authored uniform rock"},"selected_sa_periods_s":[]
            }))?;
        let intensity_config = eew_products::source_intensity::FieldConfig {
            component_model_id: eew_products::source_intensity::COMPONENT_MODEL_ID.to_owned(),
            gmice_model_id: eew_products::intensity::WORDEN_BILINEAR_ID.to_owned(),
            region: eew_products::source_intensity::Region::California,
            distance_basis:
                eew_products::source_intensity::DistanceBasis::PointHypocentralRuptureScenario,
        };
        let children = prediction::children(
            &authored,
            &prediction_config,
            &authored_source,
            &config.fitting.grid,
            Some(&intensity_config),
        )?;
        assert_eq!(children.len(), 4);
        {
            use eew_products::{
                source_prediction::SourcePredictionField, source_v2::LiveSourceTiming,
            };

            let start = UtcTimestamp::from_unix_nanos(descriptor.start_unix_nanos)?;
            let regional = live::Publisher::new_regional(
                &producer,
                &serde_json::to_vec(&SystemSourceConfig {
                    source: config.clone(),
                    indeterminate_phase: IndeterminatePhasePolicy::Exclude,
                })?,
                "authored.mw.projection",
                start,
            )?;
            let request = prediction::RegionalPredictionRequest::from_bytes(&serde_json::to_vec(
                &prediction_config,
            )?)?;
            let projector = request.bind(&regional.summary);
            let mut source = authored_source.clone();
            source.schema_version = SourceRevisionV2::LIVE_SCHEMA.to_owned();
            let (_, recorded_config) = source
                .model_hashes
                .iter_mut()
                .find(|(name, _)| name == "development-consumed-config/1")
                .ok_or("original source configuration")?;
            recorded_config.clone_from(&regional.summary.configuration_sha256);
            let mut live = authored.envelope.clone();
            let published = live.created_utc.utc();
            let expiry = live.expiry_utc.ok_or("original cumulative lease")?.utc();
            let mono = MonotonicTimestamp::from_nanos(authored.at_ns);
            let end = MonotonicTimestamp::from_nanos(
                mono.nanos() + u64::try_from(expiry.unix_nanos() - published.unix_nanos())?,
            );
            source.live_timing = Some(LiveSourceTiming {
                fitting_performed: true,
                session_start_utc: start,
                fitting_started_utc: published,
                fitting_started_monotonic: mono,
                fitting_completed_utc: published,
                fitting_completed_monotonic: mono,
                published_utc: published,
                published_monotonic: mono,
                expiry_monotonic: end,
                clock_basis: eew_products::source_v2::LIVE_CLOCK_BASIS.to_owned(),
                data_age_qualified: false,
            });
            live.payload_schema_version = source.schema_version.clone();
            live.payload = serde_json::to_value(&source)?;
            let unbound = live.clone();
            live.producer.configuration_sha256 =
                eew_protocol::Sha256Hex::parse(&regional.summary.configuration_sha256)?;
            let at = UtcTimestamp::from_unix_nanos(published.unix_nanos() + 10_000_000)?;
            let clock = ManualClock::new(
                ServerReceiptTimestamp::new(at),
                MonotonicTimestamp::from_nanos(mono.nanos() + 10_000_000),
            );
            let projected = projector.products(&live, &clock)?;
            assert!(projector.products(&unbound, &clock).is_err());
            assert_eq!(projected.len(), 2);
            for output in projected {
                let field: SourcePredictionField = serde_json::from_value(output.payload.clone())?;
                let matching = children
                    .iter()
                    .find(|item| item.envelope.product_id == output.product_id)
                    .ok_or("existing historical model field")?;
                let historical: SourcePredictionField =
                    serde_json::from_value(matching.envelope.payload.clone())?;
                assert_eq!(field.cells, historical.cells);
                assert!(field.cells.iter().all(|cell| cell.prediction.is_some()));
                assert_eq!(field.source, source);
                assert_eq!(prediction::regional_expiry(&output)?, end);
                assert_eq!(output.created_utc.utc(), at);
                assert_eq!(output.expiry_utc, live.expiry_utc);
            }
            let at_deadline = ManualClock::new(ServerReceiptTimestamp::new(expiry), end);
            assert!(projector.products(&live, &at_deadline)?.is_empty());

            let shifted = UtcTimestamp::from_unix_nanos(expiry.unix_nanos() - 1)?;
            let early = MonotonicTimestamp::from_nanos(mono.nanos() + 10_000_000);
            let forward_step = ManualClock::new(ServerReceiptTimestamp::new(shifted), early);
            let shortened = projector.products(&live, &forward_step)?;
            assert_eq!(shortened.len(), 2);
            for output in shortened {
                assert_eq!(prediction::regional_expiry(&output)?, end);
                assert_eq!(output.created_utc.utc(), shifted);
                assert_eq!(output.expiry_utc, live.expiry_utc);
            }
            let utc_deadline = ManualClock::new(ServerReceiptTimestamp::new(expiry), early);
            assert!(projector.products(&live, &utc_deadline)?.is_empty());
            let monotonic_deadline = ManualClock::new(ServerReceiptTimestamp::new(at), end);
            assert!(projector.products(&live, &monotonic_deadline)?.is_empty());
        }
        for child in children.iter().filter(|p| {
            p.envelope.payload_schema_version == eew_products::source_intensity::FIELD_SCHEMA
        }) {
            let field: eew_products::source_intensity::SourceIntensityField =
                serde_json::from_value(child.envelope.payload.clone())?;
            field.validate()?;
            assert!(
                field
                    .cells
                    .iter()
                    .all(|c| c.estimate.is_some() && c.total_sigma_mmi.is_none())
            );
            let original = children
                .iter()
                .find(|p| p.envelope.product_id.as_str() == field.input_prediction.product_id)
                .ok_or("prediction child")?;
            assert_eq!(
                serde_json::to_value(&field.input_prediction)?,
                original.envelope.payload
            );
            assert_eq!(
                field.input_prediction_payload_sha256,
                format!(
                    "{:x}",
                    Sha256::digest(serde_json::to_vec(&original.envelope.payload)?)
                )
            );
            assert_eq!(child.at_ns, authored.at_ns);
            assert_eq!(child.operation, authored.operation);
            assert_eq!(child.envelope.created_utc, authored.envelope.created_utc);
            assert_eq!(child.envelope.expiry_utc, authored.envelope.expiry_utc);
        }
        let adaptive = eew_products::source_prediction::FieldRequest {
            grid: None,
            ..prediction_config.clone()
        };
        let model_children = prediction::children(
            &authored,
            &adaptive,
            &authored_source,
            &config.fitting.grid,
            Some(&intensity_config),
        )?;
        assert_eq!(model_children.len(), 4);
        for child in model_children.iter().filter(|p| {
            p.envelope.payload_schema_version == eew_products::source_intensity::FIELD_SCHEMA
        }) {
            let field: eew_products::source_intensity::SourceIntensityField =
                serde_json::from_value(child.envelope.payload.clone())?;
            field.validate()?;
            let original = model_children
                .iter()
                .find(|p| p.envelope.product_id.as_str() == field.input_prediction.product_id)
                .ok_or("adaptive original prediction")?;
            assert_eq!(
                serde_json::to_value(&field.input_prediction)?,
                original.envelope.payload
            );
            assert_eq!(field.cells.len(), 225);
            assert!(field.cells.iter().any(|c| c.estimate.is_some()));
            assert!(field.cells.iter().any(|c| c.estimate.is_none()));
            assert_eq!(child.envelope.expiry_utc, authored.envelope.expiry_utc);
        }
        let parent = run
            .active
            .values()
            .next()
            .ok_or("birth missing")?
            .record
            .identity;
        run.revise(vec![fit(&[0, 1, 2, 3]), fit(&[4, 5, 6, 7])], 2_000_000_000)?;
        assert_eq!(run.active.len(), 2);
        assert!(
            run.active
                .values()
                .all(
                    |track| track.record.creation_lineage == Some(EventReplacementKind::Split)
                        && track.record.parents == vec![parent]
                )
        );
        run.revise(vec![fit(&[0, 1, 2, 3, 4, 5, 6, 7])], 3_000_000_000)?;
        assert_eq!(run.active.len(), 1);
        assert_eq!(
            run.active
                .values()
                .next()
                .ok_or("merge missing")?
                .record
                .creation_lineage,
            Some(EventReplacementKind::Merge)
        );
        run.revise(Vec::new(), 4_000_000_000)?;
        assert!(run.active.is_empty());
        run.revise(vec![fit(&[0, 1, 2, 3])], 5_000_000_000)?;
        run.observations = inputs
            .iter()
            .take(4)
            .map(|input| Observation {
                id: input.observation.reference_id.to_hex(),
                station_id: input.observation.station.clone(),
                onset_utc: input.observation.arrival_utc,
                phase: Phase::P,
                receiver: point,
            })
            .collect();
        run.expire_through(15_000_000_000)?;
        assert!(run.active.is_empty());
        assert!(run.observations.is_empty());
        let before = run.output.scheduled.len();
        let mut unsupported = fit(&[0, 1, 2, 3]);
        unsupported.azimuthal_gap_degrees = 300.0;
        run.revise(vec![unsupported.clone()], 16_000_000_000)?;
        assert!(
            !run.output.scheduled[before..]
                .iter()
                .any(|p| p.envelope.product_kind == ProductKind::ArrivalField)
        );
        assert!(
            run.output.scheduled[before..]
                .iter()
                .any(|p| p.envelope.product_kind == ProductKind::SourceRevision
                    && p.envelope.payload["geometry"]["representation"] == "unknown_tentative")
        );
        unsupported.azimuthal_gap_degrees = 90.0;
        unsupported.near_scope_boundary = true;
        run.revise(vec![unsupported], 17_000_000_000)?;
        assert!(run.rays.is_empty());
        run.expire_through(27_000_000_000)?;
        let mut store = eew_protocol::ProductStore::new(eew_protocol::RevisionJournal::new(
            crate::identity("service.authored")?,
            crate::identity("epoch.authored")?,
            256,
        )?);
        for product in run.output.scheduled {
            store.apply(product.operation, product.envelope)?;
        }
        assert!(store.products().iter().all(|p| !p.lifecycle.is_current()));
        Ok(())
    }
}
