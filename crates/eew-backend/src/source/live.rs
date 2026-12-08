//! Bounded live consumer of original unselected station candidates and picks.
//! Reuses the historical fitter, lifecycle owner and native source/arrival publisher.
pub(crate) mod publication;
pub use publication::{RegionalSourceReceiver, RegionalSourceSender};

use super::{
    HistoricalSourceConfig, InputProvenance, Run, SourceBasis, SourceRunSummary,
    SystemOnsetSummary, SystemSourceConfig, error,
};
use crate::{
    scenario::ScheduledProduct,
    station_motion::{MagnitudeWaveformWindow, magnitude_group_digest},
};
use eew_core::{
    Clock, ClockReading, ComponentGroupKey, ComponentGroupRetirement,
    EVENT_LIFECYCLE_RECORD_SCHEMA, EventLifecycleCommand, EventLifecycleProducer,
    EventLifecycleRecord, EventLifecycleRef, ManualClock, NormalizedWaveformRecord,
    ResponseCorrectionProfile,
};
use eew_domain::{ContentHash, EvidenceClass, MonotonicTimestamp, UtcTimestamp};
use eew_ingest::{AdmittedChannelEpoch, SeedLinkStationKey, WaveformSourceIdentity};
use eew_products::{
    arrival::Phase,
    detection::DetectionCandidate,
    geometry::GeoPoint,
    local_magnitude::SourceMagnitudeObservation,
    phase_pick::{PhaseFamily, PhasePick, PickState},
    source_v2::{LiveSourceTiming, SourceRevisionV2},
};
use eew_protocol::{
    Lifecycle, LineageKind, Operation, ProducerIdentity, ProductEnvelope, ProductKind,
    ProtocolTimestamp, Sha256Hex,
};
use eew_source::Observation;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

pub use super::registered::RegisteredSourceEventAnchor;
pub use eew_products::local_magnitude::SOURCE_MAGNITUDE_SCHEMA;

pub const MAX_CONFIG_BYTES: usize = 65_536;
pub const MAX_PRODUCTS: usize = 2_000;
pub const HYPOTHESIS_SCHEMA: &str = "eew.product.event-hypothesis/1";

/// Match the two original, active envelopes emitted for one regional event revision.
#[must_use]
pub fn match_event_revision(
    source: &ProductEnvelope,
    hypothesis: &ProductEnvelope,
) -> Option<EventLifecycleRef> {
    source.validate().ok()?;
    hypothesis.validate().ok()?;
    let body: SourceRevisionV2 = serde_json::from_value(source.payload.clone()).ok()?;
    body.validate().ok()?;
    let timing = body.live_timing.as_ref()?;
    let hypothesis_timing: LiveSourceTiming =
        serde_json::from_value(hypothesis.payload["live_timing"].clone()).ok()?;
    let original: EventLifecycleRecord =
        serde_json::from_value(hypothesis.payload["event_lifecycle"].clone()).ok()?;
    let identity = original.identity;
    let stem = format!(
        "event.{}.{}",
        identity.event_id.authority_sha256.to_hex(),
        identity.event_id.sequence
    );
    (source.product_kind == ProductKind::SourceRevision
        && source.payload_schema_version == SourceRevisionV2::LIVE_SCHEMA
        && hypothesis.product_kind == ProductKind::EventHypothesis
        && hypothesis.payload_schema_version == HYPOTHESIS_SCHEMA
        && source.lifecycle == Lifecycle::Active
        && hypothesis.lifecycle == source.lifecycle
        && source.product_id.as_str() == format!("{stem}.source")
        && source.product_id.as_str() == body.product_id
        && hypothesis.product_id.as_str() == format!("{stem}.hypothesis")
        && hypothesis.payload["hypothesis_id"] == stem
        && hypothesis.payload["schema_version"] == HYPOTHESIS_SCHEMA
        && hypothesis.payload["revisions"] == serde_json::json!([body.revision])
        && hypothesis.payload["assigned_pick_ids"] == source.payload["input_observation_ids"]
        && hypothesis.payload["lifecycle"] == source.payload["lifecycle"]
        && hypothesis.payload["experimental"] == true
        && hypothesis.payload["warning_capability"] == false
        && hypothesis.revision == source.revision
        && source.revision.get() == u64::from(body.revision)
        && identity.revision == source.revision.get()
        && identity.event_id.sequence > 0
        && !original.state.is_terminal()
        && original.schema_version == EVENT_LIFECYCLE_RECORD_SCHEMA
        && original.supersedes_revision == body.supersedes_revision.map(u64::from)
        && !original.evidence_refs.is_empty()
        && original
            .evidence_refs
            .windows(2)
            .all(|refs| refs[0] < refs[1])
        && serde_json::to_value(original.evidence_class).ok()? == source.payload["evidence_class"]
        && source.producer == hypothesis.producer
        && source.lineage == hypothesis.lineage
        && source.created_utc == hypothesis.created_utc
        && source.effective_utc == hypothesis.effective_utc
        && source.expiry_utc == hypothesis.expiry_utc
        && *timing == hypothesis_timing
        && original.generated_at_monotonic <= timing.published_monotonic
        && timing.expiry_monotonic <= original.expires_at_monotonic)
        .then_some(identity)
}

const MAX_EPOCHS: usize = 256;
const MAX_CANDIDATES: usize = 512;
const MAX_PICKS: usize = 512;
const MAX_STATION_CONFIGURATIONS: usize = 64;
const COMPUTE_BUDGET: Duration = Duration::from_millis(500);

/// Decode and validate the exact bounded JSON accepted by the live source fitter.
pub fn decode_configuration(bytes: &[u8]) -> Result<SystemSourceConfig, crate::BackendError> {
    if bytes.len() > MAX_CONFIG_BYTES {
        return Err(error("live source configuration/authority capacity"));
    }
    let config: SystemSourceConfig = serde_json::from_slice(bytes).map_err(error)?;
    config.validate().map_err(error)?;
    if config.source.ground_motion.is_some() || config.source.intensity.is_some() {
        return Err(error(
            "live source prediction/intensity requires its live consumer contract",
        ));
    }
    Ok(config)
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Summary {
    pub configuration_sha256: String,
    pub original_config_sha256: String,
    pub config: SystemSourceConfig,
    pub onsets: SystemOnsetSummary,
    pub source: SourceRunSummary,
    pub registered_epochs: usize,
    pub active_hypotheses: usize,
    pub published_products: u64,
    pub withdrawn_products: u64,
}

#[derive(Default, PartialEq, Serialize)]
pub struct AvailabilityRefusals {
    before_station_reset: u64,
    processing_window_elapsed: u64,
    onset_ahead_of_host_utc: u64,
    onset_age_at_least_window: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    before_source_recovery: Option<u64>,
}

enum AvailabilityRefusal {
    BeforeStationReset,
    ProcessingWindowElapsed,
    OnsetAheadOfHostUtc,
    OnsetAgeAtLeastWindow,
    BeforeSourceRecovery,
}

struct Epoch {
    admitted: AdmittedChannelEpoch,
    registered: ClockReading,
    normalization: serde_json::Value,
    regional_group: Option<ComponentGroupKey>,
    outside_finalized_sample_horizon: bool,
}
struct Candidate {
    product: ProductEnvelope,
    payload: DetectionCandidate,
    deadline: MonotonicTimestamp,
}

struct PickWitness {
    digest: ContentHash,
    retain_until: Option<MonotonicTimestamp>,
}

#[derive(Clone, Copy)]
struct StationDetectorAuthority {
    configuration: StationDetectorConfiguration,
    reset_at: Option<MonotonicTimestamp>,
}

#[derive(Clone, Copy, Serialize)]
pub struct StationDetectorConfiguration {
    pub configuration_sha256: Sha256Hex,
    pub response_profile: ResponseCorrectionProfile,
}

fn matches_station(candidate: &DetectionCandidate, station: &SeedLinkStationKey) -> bool {
    let stream = &candidate.stream;
    stream.network == station.network()
        && stream.station == station.station()
        && std::iter::once(&stream.canonical_source)
            .chain(&stream.contributing_sources)
            .all(|source| {
                WaveformSourceIdentity::from_fdsn_source_id(source).is_ok_and(|identity| {
                    identity.source().canonical() == source
                        && identity.network() == station.network()
                        && identity.station() == station.station()
                })
            })
}

#[derive(Default)]
struct FittingWorkWindow {
    updates: VecDeque<(MonotonicTimestamp, u64)>,
    evaluations: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FitWorkLimit {
    Updates,
    Evaluations,
    FitEvaluations,
    Observations,
    CandidateWitnesses,
    PickWitnesses,
    ReceiverEpochs,
}

impl FitWorkLimit {
    fn unavailable_reason(self) -> &'static str {
        match self {
            Self::Updates => "regional source observation-window update capacity",
            Self::Evaluations => "regional source observation-window evaluation capacity",
            Self::FitEvaluations => "regional source single-fit evaluation capacity",
            Self::Observations => "regional source observation capacity",
            Self::CandidateWitnesses => "regional source candidate witness capacity",
            Self::PickWitnesses => "regional source original pick witness capacity",
            Self::ReceiverEpochs => "regional source receiver epoch capacity",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct FitRetry {
    pub limit: FitWorkLimit,
    pub retry_at_monotonic: MonotonicTimestamp,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum FitWorkTransition {
    Deferred(FitRetry),
    Resumed,
}

#[derive(Debug, PartialEq)]
enum WorkAllowance {
    Granted(u64),
    Deferred(FitRetry),
}

#[derive(Debug, PartialEq)]
enum FitAttempt {
    Complete(eew_source::AssociationResult),
    Deferred(FitRetry),
}

impl FittingWorkWindow {
    fn allowance(
        &mut self,
        started: MonotonicTimestamp,
        config: &HistoricalSourceConfig,
    ) -> Result<WorkAllowance, crate::BackendError> {
        while let Some(&(previous, evaluations)) = self.updates.front() {
            if started.nanos().saturating_sub(previous.nanos()) < config.observation_window_nanos {
                break;
            }
            self.updates.pop_front();
            self.evaluations -= evaluations;
        }
        if self.updates.len() >= config.maximum_updates {
            return self
                .retry(config, FitWorkLimit::Updates)
                .map(WorkAllowance::Deferred);
        }
        let remaining = config.maximum_total_evaluations - self.evaluations;
        if remaining == 0 {
            return self
                .retry(config, FitWorkLimit::Evaluations)
                .map(WorkAllowance::Deferred);
        }
        Ok(WorkAllowance::Granted(
            remaining.min(config.fitting.maximum_evaluations),
        ))
    }

    fn retry(
        &self,
        config: &HistoricalSourceConfig,
        limit: FitWorkLimit,
    ) -> Result<FitRetry, crate::BackendError> {
        let released = self
            .updates
            .iter()
            .find(|(_, evaluations)| limit == FitWorkLimit::Updates || *evaluations != 0)
            .ok_or_else(|| error("missing charged source work"))?;
        Ok(FitRetry {
            limit,
            retry_at_monotonic: observation_deadline(released.0, config.observation_window_nanos)?,
        })
    }

    fn record(&mut self, started: MonotonicTimestamp, evaluations: u64) {
        self.updates.push_back((started, evaluations));
        self.evaluations += evaluations;
    }
}

/// Experimental source track consuming original station products and admitted receiver epochs.
pub struct Publisher {
    state: Run<'static>,
    bytes: Vec<u8>,
    pipeline: Sha256Hex,
    station_detectors: BTreeMap<SeedLinkStationKey, StationDetectorAuthority>,
    candidates: BTreeMap<String, Candidate>,
    picks: BTreeMap<String, PickWitness>,
    regional_work: Option<FittingWorkWindow>,
    fit_retry: Option<FitRetry>,
    omitted_observation_deadline: Option<MonotonicTimestamp>,
    witness_recovery: Option<FitRetry>,
    receiver_retry: Option<FitRetry>,
    receiver_reoffer_at: Option<MonotonicTimestamp>,
    fit_work_transition: Option<FitWorkTransition>,
    epochs: BTreeMap<(String, ContentHash), Epoch>,
    last_monotonic: Option<MonotonicTimestamp>,
    invalidated: bool,
    withdrawal_already_published: bool,
    disabled: bool,
    published_heads: BTreeMap<eew_protocol::OpaqueId, ProductEnvelope>,
    availability_refusals: AvailabilityRefusals,
    pub summary: Summary,
}

#[derive(Clone, Copy)]
enum Profile {
    Legacy,
    Recorded,
    Regional,
    RegionalLocalMagnitude,
}

fn digest(product: &ProductEnvelope) -> Result<ContentHash, crate::BackendError> {
    Ok(ContentHash::from_bytes(
        Sha256::digest(serde_json::to_vec(product).map_err(error)?).into(),
    ))
}
fn pin(product: &ProductEnvelope) -> Result<eew_protocol::LineageReference, crate::BackendError> {
    let mut pin = crate::scenario::lineage(LineageKind::Product, product.product_id.as_str())?;
    pin.sha256 = Some(Sha256Hex::parse(&digest(product)?.to_hex()).map_err(error)?);
    Ok(pin)
}

impl Publisher {
    pub fn new(
        producer: &ProducerIdentity,
        bytes: &[u8],
        authority: &str,
        start: UtcTimestamp,
    ) -> Result<Self, crate::BackendError> {
        Self::with_profile(
            producer,
            bytes,
            authority,
            start,
            Profile::Legacy,
            BTreeMap::new(),
        )
    }

    /// Selects the finite recorded source profile with scoped station loss.
    pub fn new_recorded(
        producer: &ProducerIdentity,
        bytes: &[u8],
        authority: &str,
        start: UtcTimestamp,
    ) -> Result<Self, crate::BackendError> {
        Self::with_profile(
            producer,
            bytes,
            authority,
            start,
            Profile::Recorded,
            BTreeMap::new(),
        )
    }

    /// Uses the declared detector configuration for each recorded station.
    pub fn new_recorded_station_scoped(
        producer: &ProducerIdentity,
        bytes: &[u8],
        authority: &str,
        start: UtcTimestamp,
        configurations: BTreeMap<SeedLinkStationKey, StationDetectorConfiguration>,
    ) -> Result<Self, crate::BackendError> {
        Self::with_station_detectors(
            producer,
            bytes,
            authority,
            start,
            Profile::Recorded,
            configurations,
        )
    }

    /// Keeps the regional rolling work limits with an exact detector configuration per station.
    pub fn new_regional_station_scoped(
        producer: &ProducerIdentity,
        bytes: &[u8],
        authority: &str,
        start: UtcTimestamp,
        configurations: BTreeMap<SeedLinkStationKey, StationDetectorConfiguration>,
    ) -> Result<Self, crate::BackendError> {
        Self::with_station_detectors(
            producer,
            bytes,
            authority,
            start,
            Profile::Regional,
            configurations,
        )
    }

    /// Uses original station-scoped picks and bounded causal local-magnitude inputs.
    pub fn new_regional_station_scoped_with_local_magnitude(
        producer: &ProducerIdentity,
        bytes: &[u8],
        authority: &str,
        start: UtcTimestamp,
        configurations: BTreeMap<SeedLinkStationKey, StationDetectorConfiguration>,
    ) -> Result<Self, crate::BackendError> {
        Self::with_station_detectors(
            producer,
            bytes,
            authority,
            start,
            Profile::RegionalLocalMagnitude,
            configurations,
        )
    }

    fn with_station_detectors(
        producer: &ProducerIdentity,
        bytes: &[u8],
        authority: &str,
        start: UtcTimestamp,
        profile: Profile,
        configurations: BTreeMap<SeedLinkStationKey, StationDetectorConfiguration>,
    ) -> Result<Self, crate::BackendError> {
        if configurations.is_empty() || configurations.len() > MAX_STATION_CONFIGURATIONS {
            return Err(error(
                "recorded source station detector configuration bounds",
            ));
        }
        if configurations.values().any(|configuration| {
            !matches!(
                configuration.response_profile,
                ResponseCorrectionProfile::CompensatedAnchorV5
                    | ResponseCorrectionProfile::NyquistRegularizedV6
                    | ResponseCorrectionProfile::CompensatedDelaySearchV7
            )
        }) {
            return Err(error("unsupported source station response profile"));
        }
        Self::with_profile(producer, bytes, authority, start, profile, configurations)
    }

    pub fn new_regional(
        producer: &ProducerIdentity,
        bytes: &[u8],
        authority: &str,
        start: UtcTimestamp,
    ) -> Result<Self, crate::BackendError> {
        Self::with_profile(
            producer,
            bytes,
            authority,
            start,
            Profile::Regional,
            BTreeMap::new(),
        )
    }

    fn with_profile(
        producer: &ProducerIdentity,
        bytes: &[u8],
        authority: &str,
        start: UtcTimestamp,
        profile: Profile,
        configurations: BTreeMap<SeedLinkStationKey, StationDetectorConfiguration>,
    ) -> Result<Self, crate::BackendError> {
        if authority.is_empty() || authority.len() > 256 {
            return Err(error("live source configuration/authority capacity"));
        }
        let config = decode_configuration(bytes)?;
        let original_config_sha256 = format!("{:x}", Sha256::digest(bytes));
        let detector_identity = if configurations.is_empty() {
            serde_json::to_value(producer.configuration_sha256).map_err(error)?
        } else {
            serde_json::to_value(
                configurations
                    .iter()
                    .map(|(station, hash)| (station.network(), station.station(), hash))
                    .collect::<Vec<_>>(),
            )
            .map_err(error)?
        };
        let hash = ContentHash::from_bytes(
            Sha256::digest(
                serde_json::to_vec(&(
                    match profile {
                        Profile::RegionalLocalMagnitude => {
                            "eew-backend/live-system-source/8/regional-causal-local-magnitude"
                        }
                        Profile::Regional if !configurations.is_empty() => {
                            "eew-backend/live-system-source/7/regional-station-detector-configuration"
                        }
                        Profile::Regional => {
                            "eew-backend/live-system-source/6/regional-station-loss"
                        }
                        Profile::Recorded if !configurations.is_empty() => {
                            "eew-backend/live-system-source/recorded/2/station-detector-configuration"
                        }
                        Profile::Recorded => {
                            "eew-backend/live-system-source/recorded/1/station-loss"
                        }
                        Profile::Legacy => "eew-backend/live-system-source/1",
                    },
                    &original_config_sha256,
                    super::configuration_hash(&config.source),
                    config.indeterminate_phase,
                    detector_identity,
                    COMPUTE_BUDGET.as_nanos(),
                    MAX_EPOCHS,
                    MAX_CANDIDATES,
                    MAX_PICKS,
                ))
                .map_err(error)?,
            )
            .into(),
        );
        let namespace = ContentHash::from_bytes(
            Sha256::digest(
                serde_json::to_vec(&("eew-live-source-authority/1", authority, start, hash))
                    .map_err(error)?,
            )
            .into(),
        );
        let pipeline = producer.configuration_sha256;
        let mut producer = producer.clone();
        producer.component = "eew-backend/live-system-source".to_owned();
        producer.configuration_sha256 = Sha256Hex::parse(&hash.to_hex()).map_err(error)?;
        let mut state = Run::new_base(
            &config.source,
            &producer,
            namespace,
            hash,
            SourceBasis::LiveSystemOnsets {
                assume_indeterminate_p: config.indeterminate_phase
                    == super::IndeterminatePhasePolicy::AssumeP,
            },
            start,
            EvidenceClass::ComponentOnly,
        )?;
        if matches!(profile, Profile::RegionalLocalMagnitude) {
            state.regional_magnitude = Some(super::magnitude::RegionalWaveforms::default());
        }
        let summary = Summary {
            configuration_sha256: hash.to_hex(),
            original_config_sha256,
            config: config.clone(),
            onsets: SystemOnsetSummary {
                scientific_path_available: true,
                indeterminate_phase: config.indeterminate_phase,
                ..Default::default()
            },
            source: state.output.summary.clone(),
            registered_epochs: 0,
            active_hypotheses: 0,
            published_products: 0,
            withdrawn_products: 0,
        };
        Ok(Self {
            state,
            bytes: bytes.to_vec(),
            pipeline,
            station_detectors: configurations
                .into_iter()
                .map(|(station, configuration)| {
                    (
                        station,
                        StationDetectorAuthority {
                            configuration,
                            reset_at: None,
                        },
                    )
                })
                .collect(),
            candidates: BTreeMap::new(),
            picks: BTreeMap::new(),
            regional_work: matches!(profile, Profile::Regional | Profile::RegionalLocalMagnitude)
                .then(FittingWorkWindow::default),
            fit_retry: None,
            omitted_observation_deadline: None,
            witness_recovery: None,
            receiver_retry: None,
            receiver_reoffer_at: None,
            fit_work_transition: None,
            epochs: BTreeMap::new(),
            last_monotonic: None,
            invalidated: false,
            withdrawal_already_published: false,
            disabled: false,
            published_heads: BTreeMap::new(),
            availability_refusals: AvailabilityRefusals::default(),
            summary,
        })
    }

    pub fn original_config(&self) -> &[u8] {
        &self.bytes
    }

    pub fn register(
        &mut self,
        record: &NormalizedWaveformRecord,
        clock: &dyn Clock,
    ) -> Result<(), crate::BackendError> {
        self.register_with_finalized_progress(record, None, clock)
    }

    /// Register an accepted record with the earlier sample cut used by its
    /// station assembler to reject closed waveform windows.
    pub fn register_with_finalized_progress(
        &mut self,
        record: &NormalizedWaveformRecord,
        prior_finalized_start_utc: Option<UtcTimestamp>,
        clock: &dyn Clock,
    ) -> Result<(), crate::BackendError> {
        if self.disabled {
            return Ok(());
        }
        let recovery_clock = if self.receiver_retry.is_some() {
            let reading = clock.now()?;
            self.check_publication_clock(reading.monotonic)?;
            self.reopen_receiver_registry(reading.monotonic);
            Some(reading)
        } else {
            None
        };
        let epoch = record.metadata().epoch();
        let key = (epoch.source().canonical().to_owned(), epoch.epoch_sha256());
        let regional_group = self
            .regional_work
            .is_some()
            .then(|| ComponentGroupKey::for_record(record).map_err(error))
            .transpose()?;
        if let Some(existing) = self.epochs.get(&key) {
            if existing.admitted != *epoch {
                return Err(error("live source metadata epoch rewrite"));
            }
            if existing.regional_group == regional_group {
                return Ok(());
            }
        }
        if self.receiver_retry.is_some() {
            return self.refuse_receiver_capacity();
        }
        let registered = recovery_clock.map_or_else(|| clock.now(), Ok)?;
        if let Some(group) = &regional_group {
            self.retire_ended_receiver_epochs(
                group,
                prior_finalized_start_utc,
                registered.utc.utc(),
            );
        }
        if self.epochs.len() >= MAX_EPOCHS && !self.epochs.contains_key(&key) {
            if regional_group.is_none() {
                return Err(capacity("live source metadata capacity"));
            }
            let cut = observation_deadline(
                registered.monotonic,
                self.summary.config.source.observation_window_nanos,
            )?;
            self.receiver_retry = Some(FitRetry {
                limit: FitWorkLimit::ReceiverEpochs,
                retry_at_monotonic: cut,
            });
            self.receiver_reoffer_at = Some(cut);
            return self.refuse_receiver_capacity();
        }
        self.epochs.insert(
            key,
            Epoch {
                admitted: epoch.clone(),
                registered,
                normalization: serde_json::to_value(record.summary()).map_err(error)?,
                regional_group,
                outside_finalized_sample_horizon: false,
            },
        );
        self.summary.registered_epochs = self.epochs.len();
        Ok(())
    }

    /// Latest admission cut. The live station owners can reoffer their current
    /// receiver metadata on accepted waveforms at or after this cut.
    pub fn receiver_reoffer_at(&self) -> Option<MonotonicTimestamp> {
        self.receiver_reoffer_at
    }

    fn refuse_receiver_capacity(&mut self) -> Result<(), crate::BackendError> {
        let count = self
            .state
            .output
            .summary
            .receiver_capacity_refusals
            .get_or_insert(0);
        *count = count
            .checked_add(1)
            .ok_or_else(|| error("source receiver capacity refusal count overflow"))?;
        Ok(())
    }

    fn reopen_receiver_registry(&mut self, now: MonotonicTimestamp) {
        // Wait for the deferral update to withdraw current source products,
        // even when the first update after the refusal is already due.
        if self
            .receiver_retry
            .is_some_and(|retry| self.fit_retry == Some(retry) && now >= retry.retry_at_monotonic)
        {
            self.epochs.clear();
            self.summary.registered_epochs = 0;
            if let Some(waveforms) = &mut self.state.regional_magnitude {
                waveforms.clear();
            }
            self.receiver_retry = None;
        }
    }

    fn retire_ended_receiver_epochs(
        &mut self,
        group: &ComponentGroupKey,
        prior_finalized_start_utc: Option<UtcTimestamp>,
        now_utc: UtcTimestamp,
    ) {
        let horizon = i128::from(self.summary.config.source.observation_window_nanos);
        // Host UTC alone cannot retire receiver evidence on a forward step.
        // Retain the independently finalized sample bound across later arrivals.
        let oldest_sample_onset =
            prior_finalized_start_utc.map(|cut| i128::from(cut.unix_nanos()) - horizon);
        let oldest_host_onset = i128::from(now_utc.unix_nanos()) - horizon;
        self.epochs.retain(|_, epoch| {
            let Some(end) = epoch.admitted.end_utc().map(|end| end.unix_nanos()) else {
                return true;
            };
            if epoch.regional_group.as_ref() == Some(group) {
                epoch.outside_finalized_sample_horizon |=
                    oldest_sample_onset.is_some_and(|cut| end <= cut);
            }
            // Existing candidate and pick witnesses keep their original leases.
            // A new observation still needs the exact original receiver epoch.
            !(epoch.outside_finalized_sample_horizon && end <= oldest_host_onset)
        });
    }

    /// Retire receiver context tied to the station's exact closed metadata
    /// group. Accepted source observations retain their original typed pins.
    pub fn retire_regional_receiver_group(
        &mut self,
        retirement: &ComponentGroupRetirement,
    ) -> Result<(), crate::BackendError> {
        if let Some(waveforms) = &mut self.state.regional_magnitude {
            waveforms.retire_group(magnitude_group_digest(&retirement.group)?);
        }
        let mut removed = std::collections::BTreeSet::new();
        self.epochs.retain(|(source, hash), epoch| {
            if epoch.regional_group.as_ref() == Some(&retirement.group) {
                removed.insert((source.clone(), hash.to_hex()));
                false
            } else {
                true
            }
        });
        if !removed.is_empty() {
            self.candidates.retain(|_, candidate| {
                let stream = &candidate.payload.stream;
                !removed.contains(&(
                    stream.canonical_source.clone(),
                    stream.metadata_epoch.clone(),
                ))
            });
        }
        self.summary.registered_epochs = self.epochs.len();
        Ok(())
    }

    /// Admits waveform support produced in the same selected station batch.
    pub fn admit_regional_magnitude_waveforms(
        &mut self,
        station: &SeedLinkStationKey,
        windows: Vec<MagnitudeWaveformWindow>,
        now: ClockReading,
    ) -> Result<(), crate::BackendError> {
        if self.disabled || windows.is_empty() {
            return Ok(());
        }
        let waveforms = self
            .state
            .regional_magnitude
            .as_mut()
            .ok_or_else(|| error("regional magnitude is not selected"))?;
        let site = format!("{}.{}", station.network(), station.station());
        if !self.station_detectors.contains_key(station)
            || windows.iter().any(|window| window.site_id != site)
        {
            return Err(error("regional magnitude station authority mismatch"));
        }
        waveforms.admit(windows, now)
    }

    /// Invalidates waveform evidence without withdrawing independent picks.
    pub fn retire_regional_magnitude_station(&mut self, station: &SeedLinkStationKey) {
        if let Some(waveforms) = &mut self.state.regional_magnitude {
            waveforms.retire_station(&format!("{}.{}", station.network(), station.station()));
        }
    }

    /// Regional diagnostics describe refusals at the configured clock boundary.
    pub fn availability_refusals(&self) -> Option<&AvailabilityRefusals> {
        (self.availability_refusals != AvailabilityRefusals::default())
            .then_some(&self.availability_refusals)
    }

    /// Retry once the regional work or incomplete observation window clears.
    pub fn fit_retry(&self) -> Option<FitRetry> {
        self.fit_retry
    }

    pub fn take_fit_work_transition(&mut self) -> Option<FitWorkTransition> {
        self.fit_work_transition.take()
    }

    fn refuse_availability(&mut self, reason: AvailabilityRefusal) {
        self.state.output.summary.availability_outside_session += 1;
        let count = match reason {
            AvailabilityRefusal::BeforeStationReset => {
                &mut self.availability_refusals.before_station_reset
            }
            AvailabilityRefusal::ProcessingWindowElapsed => {
                &mut self.availability_refusals.processing_window_elapsed
            }
            AvailabilityRefusal::OnsetAheadOfHostUtc => {
                &mut self.availability_refusals.onset_ahead_of_host_utc
            }
            AvailabilityRefusal::OnsetAgeAtLeastWindow => {
                &mut self.availability_refusals.onset_age_at_least_window
            }
            AvailabilityRefusal::BeforeSourceRecovery => self
                .availability_refusals
                .before_source_recovery
                .get_or_insert(0),
        };
        *count += 1;
    }

    fn regional_observations_full(&self) -> bool {
        self.regional_work.is_some()
            && self.state.observations.len()
                >= self.summary.config.source.fitting.maximum_observations
    }

    /// Keep one deadline for all omissions from the current regional window.
    fn omit_observation(
        &mut self,
        deadline: MonotonicTimestamp,
    ) -> Result<(), crate::BackendError> {
        self.omitted_observation_deadline = self.omitted_observation_deadline.max(Some(deadline));
        let count = self
            .state
            .output
            .summary
            .observation_capacity_refusals
            .get_or_insert(0);
        *count = count
            .checked_add(1)
            .ok_or_else(|| error("source observation capacity refusal count overflow"))?;
        Ok(())
    }

    fn regional_witness_room(
        &mut self,
        limit: FitWorkLimit,
        full: bool,
        produced: MonotonicTimestamp,
        now: MonotonicTimestamp,
    ) -> Result<bool, crate::BackendError> {
        if self.receiver_retry.is_some()
            || self.receiver_reoffer_at.is_some_and(|cut| produced < cut)
        {
            self.refuse_availability(AvailabilityRefusal::BeforeSourceRecovery);
            return Ok(false);
        }
        let recovering = self
            .witness_recovery
            .is_some_and(|cut| now < cut.retry_at_monotonic);
        if !recovering {
            if self
                .witness_recovery
                .is_some_and(|cut| produced < cut.retry_at_monotonic)
            {
                self.refuse_availability(AvailabilityRefusal::BeforeSourceRecovery);
                return Ok(false);
            }
            if !full {
                return Ok(true);
            }
            // Keep known witnesses through their original leases and restart
            // admission at a fixed cut even while fresh input keeps arriving.
            self.witness_recovery = Some(FitRetry {
                limit,
                retry_at_monotonic: observation_deadline(
                    now,
                    self.summary.config.source.observation_window_nanos,
                )?,
            });
        }
        let count = self
            .state
            .output
            .summary
            .witness_capacity_refusals
            .get_or_insert(0);
        *count = count
            .checked_add(1)
            .ok_or_else(|| error("source witness capacity refusal count overflow"))?;
        Ok(false)
    }

    fn defer_fit(&mut self, retry: FitRetry, at: u64) -> Result<(), crate::BackendError> {
        if self.fit_retry == Some(retry) {
            return Ok(());
        }
        if self.fit_retry.is_none() {
            self.state.revise(Vec::new(), at)?;
        }
        self.summary.onsets.scientific_path_available = false;
        self.summary.onsets.scientific_path_unavailable_reason =
            Some(retry.limit.unavailable_reason().to_owned());
        self.fit_retry = Some(retry);
        self.fit_work_transition = Some(FitWorkTransition::Deferred(retry));
        Ok(())
    }

    fn admit_pick(
        &mut self,
        product: &ProductEnvelope,
        now: ClockReading,
        scope: Option<(&SeedLinkStationKey, &StationDetectorAuthority)>,
    ) -> Result<Option<Observation>, crate::BackendError> {
        self.summary.onsets.picks_observed += 1;
        let pipeline = scope.map_or(self.pipeline, |(_, authority)| {
            authority.configuration.configuration_sha256
        });
        if scope.is_some() && product.producer.configuration_sha256 != pipeline {
            return Err(error(
                "recorded pick belongs to a different station detector configuration",
            ));
        }
        let hash = digest(product)?;
        if let Some(previous) = self.picks.get(product.product_id.as_str()) {
            if previous.digest != hash {
                return Err(error("live source original pick rewrite"));
            }
            self.state.output.summary.duplicate_references += 1;
            return Ok(None);
        }
        if self.regional_work.is_none() && self.picks.len() >= MAX_PICKS {
            return Err(capacity("live source original pick capacity"));
        }
        let pick: PhasePick = serde_json::from_value(product.payload.clone()).map_err(error)?;
        pick.validate().map_err(error)?;
        if let Some((station, authority)) = scope {
            let timing = pick
                .timing
                .as_ref()
                .ok_or_else(|| error("recorded station pick availability missing"))?;
            if authority
                .reset_at
                .is_some_and(|reset| timing.station_processing.adapter_compute.completed_at < reset)
            {
                self.refuse_availability(AvailabilityRefusal::BeforeStationReset);
                return Ok(None);
            }
            if self
                .candidates
                .get(&pick.candidate_id)
                .is_some_and(|candidate| {
                    !matches_station(&candidate.payload, station)
                        || candidate.product.producer.configuration_sha256
                            != product.producer.configuration_sha256
                })
            {
                return Err(error(
                    "recorded pick original authority differs from its station candidate",
                ));
            }
        }
        let retain_until = if self.regional_work.is_some() {
            let timing = pick
                .timing
                .as_ref()
                .ok_or_else(|| error("regional original pick availability missing"))?;
            let completed = timing.station_processing.adapter_compute.completed_at;
            if product.payload_schema_version != eew_products::phase_pick::PHASE_PICK_SCHEMA
                || product.product_id.as_str() != eew_station::envelope::pick_product_id(&pick)
                || product.revision != eew_protocol::Revision::FIRST
                || product.producer.configuration_sha256 != pipeline
                || !matches_publication_clock(
                    product,
                    completed,
                    now,
                    timing.station_processing.utc.product_created_at,
                )
            {
                return Err(error(
                    "regional original pick authority or availability mismatch",
                ));
            }
            let deadline = observation_deadline(
                completed,
                self.summary.config.source.observation_window_nanos,
            )?;
            if now.monotonic >= deadline {
                self.refuse_availability(AvailabilityRefusal::ProcessingWindowElapsed);
                return Ok(None);
            }
            if !self.regional_witness_room(
                FitWorkLimit::PickWitnesses,
                self.picks.len() >= MAX_PICKS,
                completed,
                now.monotonic,
            )? {
                return Ok(None);
            }
            Some(deadline)
        } else {
            None
        };
        self.picks.insert(
            product.product_id.as_str().to_owned(),
            PickWitness {
                digest: hash,
                retain_until,
            },
        );
        if pick.state != PickState::Refined {
            self.summary.onsets.non_refined_picks += 1;
            return Ok(None);
        }
        let Some(candidate) = self.candidates.get(&pick.candidate_id) else {
            self.summary.onsets.missing_candidate += 1;
            return Ok(None);
        };
        let timing = pick
            .timing
            .as_ref()
            .ok_or_else(|| error("live pick availability missing"))?;
        if product.payload_schema_version != eew_products::phase_pick::PHASE_PICK_SCHEMA
            || product.product_id.as_str() != eew_station::envelope::pick_product_id(&pick)
            || product.lifecycle != Lifecycle::Active
            || product.revision != eew_protocol::Revision::FIRST
            || product.producer.configuration_sha256 != pipeline
            || pick.picker.threshold_basis
                != Some(eew_products::detection::ThresholdBasis::Unselected)
            || pick.picker.refiner.as_ref().is_none_or(|r| {
                r.threshold_basis != Some(eew_products::detection::ThresholdBasis::Unselected)
            })
            || !pick.experimental
            || pick.warning_capability
            || !matches_publication_clock(
                product,
                timing.station_processing.adapter_compute.completed_at,
                now,
                timing.station_processing.utc.product_created_at,
            )
            || product.effective_utc.utc() != pick.onset_utc
            || candidate.payload.created_at_utc > product.created_utc.utc()
            || candidate.payload.created_at_monotonic > now.monotonic
            || timing.station_processing.adapter_compute.completed_at
                < candidate.payload.created_at_monotonic
        {
            return Err(error(
                "live pick original authority or availability mismatch",
            ));
        }
        let conditional_age = now
            .utc
            .utc()
            .unix_nanos()
            .checked_sub(pick.onset_utc.unix_nanos())
            .ok_or_else(|| error("source conditional input age overflow"))?;
        if conditional_age < 0 {
            self.refuse_availability(AvailabilityRefusal::OnsetAheadOfHostUtc);
            return Ok(None);
        }
        if u64::try_from(conditional_age).map_err(error)?
            >= self.summary.config.source.observation_window_nanos
        {
            self.refuse_availability(AvailabilityRefusal::OnsetAgeAtLeastWindow);
            return Ok(None);
        }
        let (phase, assumed) = match pick.family {
            PhaseFamily::P => {
                self.summary.onsets.p_assessments += 1;
                (Phase::P, false)
            }
            PhaseFamily::S => {
                self.summary.onsets.s_assessments += 1;
                (Phase::S, false)
            }
            PhaseFamily::Indeterminate
                if self.summary.config.indeterminate_phase
                    == super::IndeterminatePhasePolicy::AssumeP =>
            {
                self.summary.onsets.indeterminate_assumed_p += 1;
                (Phase::P, true)
            }
            PhaseFamily::Indeterminate => {
                self.summary.onsets.indeterminate_excluded += 1;
                self.state.output.summary.unsupported_phase += 1;
                return Ok(None);
            }
        };
        let mut epochs = BTreeMap::new();
        for ((source, hash), epoch) in &self.epochs {
            epochs
                .entry(source.clone())
                .or_insert_with(BTreeMap::new)
                .insert(*hash, &epoch.admitted);
        }
        let Some(metadata) = super::system::metadata(&candidate.payload, pick.onset_utc, &epochs)
        else {
            self.state.output.summary.metadata_unavailable += 1;
            return Ok(None);
        };
        let anchor = metadata
            .iter()
            .find(|epoch| epoch.source().canonical() == candidate.payload.stream.canonical_source)
            .ok_or_else(|| error("live source metadata anchor missing"))?;
        let Ok(receiver) = GeoPoint::new(
            anchor.latitude_degrees(),
            anchor.longitude_degrees(),
            (anchor.depth_meters() - anchor.elevation_meters()) / 1000.,
        ) else {
            self.state.output.summary.metadata_unavailable += 1;
            return Ok(None);
        };
        let mut lineage = vec![pin(product)?, pin(&candidate.product)?];
        let mut pins = Vec::new();
        for epoch in metadata {
            let ingress =
                &self.epochs[&(epoch.source().canonical().to_owned(), epoch.epoch_sha256())];
            if ingress.registered.monotonic > now.monotonic {
                return Err(error("future metadata admission"));
            }
            for (prefix, hash) in [
                ("stationxml", epoch.snapshot_sha256()),
                ("metadata-epoch", epoch.epoch_sha256()),
            ] {
                lineage.push(super::pinned_lineage(
                    LineageKind::ProviderObject,
                    prefix,
                    hash,
                )?);
            }
            pins.push(serde_json::json!({"source":epoch.source().canonical(),"metadata_snapshot_sha256":epoch.snapshot_sha256(),
                "metadata_epoch_sha256":epoch.epoch_sha256(),"registered":ingress.registered,
                "metadata_admission_normalization":ingress.normalization}));
        }
        let deadline = observation_deadline(
            timing.station_processing.adapter_compute.completed_at,
            self.summary.config.source.observation_window_nanos,
        )?;
        if now.monotonic >= deadline {
            self.refuse_availability(AvailabilityRefusal::ProcessingWindowElapsed);
            return Ok(None);
        }
        if self.regional_observations_full() {
            self.omit_observation(deadline)?;
            return Ok(None);
        }
        let id = hash.to_hex();
        self.state.inputs.insert(id.clone(),InputProvenance {original_id:pick.pick_id.clone(),lineage,
            expires_monotonic:Some(deadline),payload:serde_json::json!({"reference_id":id,
                "pick_product_id":product.product_id,"candidate_product_id":candidate.product.product_id,
                "source":candidate.payload.stream.canonical_source,"stream":candidate.payload.stream,
                "arrival_utc":pick.onset_utc,"availability_utc":product.created_utc.utc(),"phase_used":phase,
                "original_phase_assessment":pick.family,"phase_assumed":assumed,"original_pick":product.payload,
                "original_candidate":candidate.product.payload,"pick_product_sha256":hash.to_hex(),
                "candidate_product_sha256":digest(&candidate.product)?.to_hex(),"metadata":pins,
                "observation_expiry_monotonic":deadline,
                "product_digest_representation":"original producer ProductEnvelope serialized with serde_json::to_vec; not protocol canonical content"})});
        self.state.output.summary.admitted_observations += 1;
        Ok(Some(Observation {
            id,
            station_id: format!(
                "{}.{}",
                candidate.payload.stream.network, candidate.payload.stream.station
            ),
            onset_utc: pick.onset_utc,
            phase,
            receiver,
        }))
    }

    /// Attach a fresh registered owner before the bounded source worker accepts input.
    pub fn register_event_ledger(
        &mut self,
        root: &Path,
        software_sha256: ContentHash,
        clock: Arc<dyn Clock>,
    ) -> Result<(), crate::BackendError> {
        if self.regional_work.is_none()
            || self.last_monotonic.is_some()
            || self.state.registered_events.is_some()
        {
            return Err(error("event ledger must attach to a fresh regional source"));
        }
        self.state.registered_events = Some(super::registered::Registered::open(
            root,
            &mut self.state.owner,
            EventLifecycleProducer {
                software_sha256,
                configuration_sha256: self.state.config_hash,
            },
            clock,
        )?);
        Ok(())
    }

    #[must_use]
    pub fn event_ledger_anchor(&self) -> Option<RegisteredSourceEventAnchor> {
        self.state
            .registered_events
            .as_ref()
            .map(super::registered::Registered::anchor)
    }

    pub fn update(
        &mut self,
        parents: &[ProductEnvelope],
        clock: &dyn Clock,
    ) -> Result<Vec<ProductEnvelope>, crate::BackendError> {
        self.update_source(parents, clock, &[], None)
    }

    /// Consumes original station products under that station's detector configuration.
    pub fn update_station(
        &mut self,
        station: &SeedLinkStationKey,
        parents: &[ProductEnvelope],
        clock: &dyn Clock,
    ) -> Result<Vec<ProductEnvelope>, crate::BackendError> {
        self.update_source(parents, clock, &[], Some(station))
    }

    /// Closes hypotheses that used the specified stations and clears their
    /// pending candidate contexts. Regional receiver epochs require a new
    /// verified admission after the station generation changes.
    pub fn reset_stations(
        &mut self,
        stations: &[SeedLinkStationKey],
        clock: &dyn Clock,
    ) -> Result<Vec<ProductEnvelope>, crate::BackendError> {
        self.update_source(&[], clock, stations, None)
    }

    fn check_publication_clock(
        &self,
        reading: MonotonicTimestamp,
    ) -> Result<(), crate::BackendError> {
        if let Some(last) = self.last_monotonic
            && reading < last
        {
            return Err(crate::BackendError::PublicationClockMovedBackwards {
                previous_nanos: last.nanos(),
                observed_nanos: reading.nanos(),
            });
        }
        Ok(())
    }

    fn update_source(
        &mut self,
        parents: &[ProductEnvelope],
        clock: &dyn Clock,
        lost_stations: &[SeedLinkStationKey],
        station: Option<&SeedLinkStationKey>,
    ) -> Result<Vec<ProductEnvelope>, crate::BackendError> {
        self.fit_work_transition = None;
        if self.disabled {
            return Ok(Vec::new());
        }
        let authority = if self.station_detectors.is_empty() {
            None
        } else if let Some(station) = station {
            Some((
                station,
                self.station_detectors
                    .get(station)
                    .copied()
                    .ok_or_else(|| {
                        error("recorded source station has no detector configuration")
                    })?,
            ))
        } else if parents.is_empty() {
            None
        } else {
            return Err(error("recorded source parents require a station scope"));
        };
        let scope = authority
            .as_ref()
            .map(|(station, authority)| (*station, authority));
        let began = Instant::now();
        let deadline = began
            .checked_add(COMPUTE_BUDGET)
            .ok_or_else(|| error("source deadline overflow"))?;
        if let Some(registered) = &mut self.state.registered_events {
            registered.begin(deadline);
        }
        let started = clock.now()?;
        self.check_publication_clock(started.monotonic)?;
        self.state.actual_clock = Some(started);
        let at = u64::try_from(
            started
                .utc
                .utc()
                .unix_nanos()
                .checked_sub(self.state.origin.unix_nanos())
                .ok_or_else(|| error("live source UTC overflow"))?,
        )
        .map_err(error)?;
        self.reopen_receiver_registry(started.monotonic);
        if self.invalidated {
            if let Some(waveforms) = &mut self.state.regional_magnitude {
                waveforms.clear();
            }
            self.state.revise(Vec::new(), at)?;
            self.state.observations.clear();
            self.state.inputs.clear();
            self.candidates.clear();
            // The source intake cut also gates late parents after invalidation.
            self.fit_retry = self.fit_retry.filter(|retry| {
                Some(*retry) == self.witness_recovery || retry.limit == FitWorkLimit::ReceiverEpochs
            });
            self.omitted_observation_deadline = None;
            self.invalidated = false;
            if self.withdrawal_already_published {
                self.state.output.scheduled.clear();
                self.withdrawal_already_published = false;
            }
        }
        if let Some(waveforms) = &mut self.state.regional_magnitude {
            for station in lost_stations {
                waveforms.retire_station(&format!("{}.{}", station.network(), station.station()));
            }
            waveforms.admit(Vec::new(), started)?;
        }
        self.state.expire_through(at)?;
        if !lost_stations.is_empty() {
            self.withdraw_station_support(lost_stations, at)?;
            for station in lost_stations {
                if let Some(authority) = self.station_detectors.get_mut(station) {
                    authority.reset_at = Some(started.monotonic);
                }
            }
        }
        let before = self.state.observations.len();
        let inputs = &self.state.inputs;
        self.state.observations.retain(|obs| {
            inputs
                .get(&obs.id)
                .and_then(|i| i.expires_monotonic)
                .is_some_and(|d| started.monotonic < d)
        });
        let mut changed = before != self.state.observations.len();
        self.state.output.summary.observations_evicted += before - self.state.observations.len();
        self.candidates
            .retain(|_, c| started.monotonic < c.deadline);
        if self.regional_work.is_some() {
            self.picks.retain(|_, pick| {
                pick.retain_until
                    .is_none_or(|deadline| started.monotonic < deadline)
            });
        }
        for product in parents {
            match product.product_kind {
                ProductKind::DetectionObservation => {
                    let scheduled = ScheduledProduct {
                        at_ns: at,
                        operation: Operation::Upsert,
                        envelope: product.clone(),
                    };
                    let response =
                        scope.map(|(_, authority)| authority.configuration.response_profile);
                    let candidate =
                        super::system::candidate_payload_with_response(&scheduled, response)?;
                    let pipeline = scope.map_or(&self.pipeline, |(_, authority)| {
                        &authority.configuration.configuration_sha256
                    });
                    if &product.producer.configuration_sha256 != pipeline
                        || candidate.created_at_monotonic > started.monotonic
                        || scope.is_some_and(|(station, _)| !matches_station(&candidate, station))
                    {
                        return Err(error("live source candidate authority or clock mismatch"));
                    }
                    if scope.is_some_and(|(_, authority)| {
                        authority
                            .reset_at
                            .is_some_and(|reset| candidate.created_at_monotonic < reset)
                    }) {
                        self.refuse_availability(AvailabilityRefusal::BeforeStationReset);
                        continue;
                    }
                    if let Some(old) = self.candidates.get(&candidate.candidate_id) {
                        if old.product != *product {
                            return Err(error("live candidate rewrite"));
                        }
                        continue;
                    }
                    let full = self.candidates.len() >= MAX_CANDIDATES;
                    if self.regional_work.is_none() && full {
                        return Err(capacity("live candidate capacity"));
                    }
                    let deadline = MonotonicTimestamp::from_nanos(
                        candidate
                            .created_at_monotonic
                            .nanos()
                            .checked_add(self.summary.config.source.observation_window_nanos)
                            .ok_or_else(|| error("candidate lease overflow"))?,
                    );
                    if started.monotonic < deadline {
                        if self.regional_work.is_some()
                            && !self.regional_witness_room(
                                FitWorkLimit::CandidateWitnesses,
                                full,
                                candidate.created_at_monotonic,
                                started.monotonic,
                            )?
                        {
                            continue;
                        }
                        self.candidates.insert(
                            candidate.candidate_id.clone(),
                            Candidate {
                                product: product.clone(),
                                payload: candidate,
                                deadline,
                            },
                        );
                    }
                }
                ProductKind::PhasePick => {
                    if let Some(observation) = self.admit_pick(product, started, scope)? {
                        self.state.observations.push(observation);
                        changed = true;
                    }
                }
                _ => {}
            }
        }
        if self.state.observations.len() > self.summary.config.source.fitting.maximum_observations {
            return Err(capacity("live source observation capacity"));
        }
        let valid: std::collections::BTreeSet<_> = self
            .state
            .observations
            .iter()
            .map(|o| o.id.clone())
            .collect();
        let try_fit = self.fit_retry.map_or(changed, |retry| {
            started.monotonic >= retry.retry_at_monotonic
        });
        self.omitted_observation_deadline = self
            .omitted_observation_deadline
            .filter(|deadline| started.monotonic < *deadline);
        let mut fitted = false;
        if let Some(retry) = self.receiver_retry.or_else(|| {
            self.witness_recovery
                .filter(|cut| started.monotonic < cut.retry_at_monotonic)
        }) {
            self.defer_fit(retry, at)?;
        } else if let Some(retry_at_monotonic) = self.omitted_observation_deadline {
            self.defer_fit(
                FitRetry {
                    limit: FitWorkLimit::Observations,
                    retry_at_monotonic,
                },
                at,
            )?;
        } else if try_fit {
            match self.fit_observations(started.monotonic, deadline)? {
                FitAttempt::Complete(result) => {
                    self.state.output.summary.out_of_scope_observations =
                        result.out_of_scope_ids.len();
                    self.state.actual_clock = Some(clock.now()?);
                    self.state.revise(result.hypotheses, at)?;
                    self.state.output.summary.updates = self
                        .state
                        .output
                        .summary
                        .updates
                        .checked_add(1)
                        .ok_or_else(|| error("source update count overflow"))?;
                    fitted = true;
                    if self.fit_retry.take().is_some() {
                        self.summary.onsets.scientific_path_available = true;
                        self.summary.onsets.scientific_path_unavailable_reason = None;
                        self.fit_work_transition = Some(FitWorkTransition::Resumed);
                    }
                }
                FitAttempt::Deferred(retry) => {
                    self.defer_fit(retry, at)?;
                }
            }
        }
        if self.state.regional_magnitude.is_some() {
            self.state.actual_clock = Some(clock.now()?);
            self.state.expire_through(at)?;
            self.state.revise_magnitudes(at)?;
        }
        let completed = clock.now()?;
        if completed.monotonic < started.monotonic {
            return Err(crate::BackendError::PublicationClockMovedBackwards {
                previous_nanos: started.monotonic.nanos(),
                observed_nanos: completed.monotonic.nanos(),
            });
        }
        if began.elapsed() > COMPUTE_BUDGET
            || completed.monotonic.nanos() - started.monotonic.nanos()
                > u64::try_from(COMPUTE_BUDGET.as_nanos()).map_err(error)?
        {
            return Err(capacity(
                "live source computation/publication capacity or deadline refused",
            ));
        }
        let scheduled = std::mem::take(&mut self.state.output.scheduled);
        self.state.inputs.retain(|id, _| {
            valid.contains(id)
                || self
                    .state
                    .active
                    .values()
                    .any(|track| track.fit.observation_ids.contains(id))
        });
        let mut output: Vec<ProductEnvelope> = Vec::new();
        for mut scheduled in scheduled {
            let original_expiry = scheduled
                .envelope
                .expiry_utc
                .ok_or_else(|| error("source expiry missing"))?
                .unix_nanos();
            let original_created = scheduled.envelope.created_utc.unix_nanos();
            let remaining = u64::try_from(
                original_expiry
                    .checked_sub(original_created)
                    .ok_or_else(|| error("source expiry overflow"))?,
            )
            .map_err(error)?;
            let base: ClockReading = serde_json::from_value(
                scheduled
                    .envelope
                    .payload
                    .as_object_mut()
                    .and_then(|payload| payload.remove("live_publication_started"))
                    .ok_or_else(|| error("source publication clock absent"))?,
            )
            .map_err(error)?;
            let deadline = if scheduled.envelope.lifecycle.is_current() {
                MonotonicTimestamp::from_nanos(
                    base.monotonic
                        .nanos()
                        .checked_add(remaining)
                        .ok_or_else(|| error("source lease overflow"))?,
                )
            } else {
                completed.monotonic
            };
            if deadline < completed.monotonic {
                return Err(error("live source lease elapsed before publication"));
            }
            let expiry = UtcTimestamp::from_unix_nanos(
                completed
                    .utc
                    .utc()
                    .unix_nanos()
                    .checked_add(
                        i64::try_from(deadline.nanos() - completed.monotonic.nanos())
                            .map_err(error)?,
                    )
                    .ok_or_else(|| error("source expiry UTC overflow"))?,
            )
            .map_err(error)?;
            let timing = LiveSourceTiming {
                fitting_performed: fitted && scheduled.envelope.lifecycle.is_current(),
                session_start_utc: self.state.origin,
                fitting_started_utc: started.utc.utc(),
                fitting_started_monotonic: started.monotonic,
                fitting_completed_utc: base.utc.utc(),
                fitting_completed_monotonic: base.monotonic,
                published_utc: completed.utc.utc(),
                published_monotonic: completed.monotonic,
                expiry_monotonic: deadline,
                clock_basis: eew_products::source_v2::LIVE_CLOCK_BASIS.to_owned(),
                data_age_qualified: false,
            };
            timing.validate().map_err(error)?;
            scheduled.envelope.created_utc = ProtocolTimestamp::from_utc(completed.utc.utc());
            scheduled.envelope.effective_utc = scheduled.envelope.created_utc;
            scheduled.envelope.expiry_utc = Some(ProtocolTimestamp::from_utc(expiry));
            if scheduled.envelope.payload_schema_version == SOURCE_MAGNITUDE_SCHEMA {
                let mut magnitude: SourceMagnitudeObservation =
                    serde_json::from_value(scheduled.envelope.payload).map_err(error)?;
                magnitude.available_at_unix_nanos = completed.utc.utc().unix_nanos();
                let parent = output
                    .iter()
                    .rev()
                    .find(|parent| {
                        parent.product_id.as_str() == magnitude.source_product_id
                            && parent.revision.get() == u64::from(magnitude.source_revision)
                            && parent.lifecycle == scheduled.envelope.lifecycle
                    })
                    .ok_or_else(|| error("regional magnitude source revision absent"))?;
                let parent_payload_hash = format!(
                    "{:x}",
                    Sha256::digest(serde_json::to_vec(&parent.payload).map_err(error)?)
                );
                let pin = scheduled
                    .envelope
                    .lineage
                    .first_mut()
                    .ok_or_else(|| error("regional magnitude source pin absent"))?;
                pin.sha256 = Some(Sha256Hex::parse(&parent_payload_hash).map_err(error)?);
                magnitude.validate().map_err(error)?;
                scheduled.envelope.payload = serde_json::to_value(magnitude).map_err(error)?;
            } else if scheduled.envelope.product_kind == ProductKind::SourceRevision {
                let mut source: SourceRevisionV2 =
                    serde_json::from_value(scheduled.envelope.payload).map_err(error)?;
                source.schema_version = SourceRevisionV2::LIVE_SCHEMA.to_owned();
                source.generated_time_s =
                    super::relative_origin(completed.utc.utc(), self.state.origin);
                source.effective_time_s = source.generated_time_s;
                source.expiry_time_s = Some(super::relative_origin(expiry, self.state.origin));
                source.live_timing = Some(timing);
                source.validate().map_err(error)?;
                scheduled.envelope.payload = serde_json::to_value(source).map_err(error)?;
                scheduled.envelope.payload_schema_version =
                    SourceRevisionV2::LIVE_SCHEMA.to_owned();
            } else {
                scheduled.envelope.payload["live_timing"] =
                    serde_json::to_value(timing).map_err(error)?;
                scheduled.envelope.payload["experimental"] = serde_json::json!(true);
                scheduled.envelope.payload["warning_capability"] = serde_json::json!(false);
            }
            scheduled.envelope.validate().map_err(error)?;
            output.push(scheduled.envelope);
        }
        let mut next_ids: std::collections::BTreeSet<_> = self.published_heads.keys().collect();
        for product in &output {
            if product.lifecycle.is_current() {
                next_ids.insert(&product.product_id);
            } else {
                next_ids.remove(&product.product_id);
            }
        }
        if next_ids.len() > MAX_PRODUCTS {
            return Err(capacity("live source current output capacity"));
        }
        if self.regional_work.is_some() {
            // The output batch already carries the terminal revisions. Keep
            // allocator state and active hypotheses in the working owner.
            // The regional consumer stops if this batch cannot be admitted.
            let terminal = self
                .state
                .owner
                .records()
                .filter(|record| record.state.is_terminal())
                .map(|record| record.identity)
                .collect::<Vec<_>>();
            let publication_clock = ManualClock::new(completed.utc, completed.monotonic);
            for expected in terminal {
                self.state.apply_event_with_clock(
                    EventLifecycleCommand::PruneTerminal { expected },
                    &publication_clock,
                )?;
            }
        }
        for product in &output {
            if product.lifecycle.is_current() {
                self.published_heads
                    .insert(product.product_id.clone(), product.clone());
            } else {
                self.published_heads.remove(&product.product_id);
            }
        }
        self.last_monotonic = Some(completed.monotonic);
        self.summary.source = self.state.output.summary.clone();
        self.summary.active_hypotheses = self.state.active.len();
        self.summary.withdrawn_products +=
            u64::try_from(output.iter().filter(|p| !p.lifecycle.is_current()).count())
                .map_err(error)?;
        self.summary.published_products += output.len() as u64;
        Ok(output)
    }

    fn withdraw_station_support(
        &mut self,
        stations: &[SeedLinkStationKey],
        at: u64,
    ) -> Result<(), crate::BackendError> {
        let station_ids: BTreeSet<_> = stations
            .iter()
            .map(|station| format!("{}.{}", station.network(), station.station()))
            .collect();
        let removed: BTreeSet<_> = self
            .state
            .observations
            .iter()
            .filter(|observation| station_ids.contains(&observation.station_id))
            .map(|observation| observation.id.as_str())
            .collect();
        if !removed.is_empty() {
            let evicted = removed.len();
            let remaining = self
                .state
                .active
                .values()
                .filter(|track| {
                    !track
                        .fit
                        .observation_ids
                        .iter()
                        .any(|id| removed.contains(id.as_str()))
                })
                .map(|track| track.fit.clone())
                .collect();
            self.state.revise(remaining, at)?;
            self.state.output.summary.observations_evicted += evicted;
            self.state
                .observations
                .retain(|observation| !station_ids.contains(&observation.station_id));
        }
        self.candidates.retain(|_, candidate| {
            let stream = &candidate.payload.stream;
            !stations.iter().any(|station| {
                stream.network == station.network() && stream.station == station.station()
            })
        });
        self.epochs.retain(|_, epoch| {
            epoch.regional_group.as_ref().is_none_or(|group| {
                !stations.iter().any(|station| {
                    group.network() == station.network() && group.station() == station.station()
                })
            })
        });
        self.summary.registered_epochs = self.epochs.len();
        Ok(())
    }

    fn fit_observations(
        &mut self,
        started: MonotonicTimestamp,
        deadline: Instant,
    ) -> Result<FitAttempt, crate::BackendError> {
        let config = &self.summary.config.source;
        let fitting = &config.fitting;
        let mut limited;
        let fitting = if let Some(window) = &mut self.regional_work {
            let maximum_evaluations = match window.allowance(started, config)? {
                WorkAllowance::Granted(limit) => limit,
                WorkAllowance::Deferred(retry) => return Ok(FitAttempt::Deferred(retry)),
            };
            limited = fitting.clone();
            limited.maximum_evaluations = maximum_evaluations;
            &limited
        } else {
            if self.state.output.summary.updates >= config.maximum_updates {
                return Err(capacity("live source update capacity"));
            }
            fitting
        };
        let result = match self.state.associate_current(fitting, Some(deadline)) {
            Ok(result) => result,
            Err(eew_source::SourceError::EvaluationBudgetExceeded)
                if let Some(window) = &mut self.regional_work =>
            {
                let attempted = fitting.maximum_evaluations;
                let whole_allowance = config
                    .maximum_total_evaluations
                    .min(config.fitting.maximum_evaluations);
                if attempted < whole_allowance {
                    // Charge the shortened search before waiting for work to expire.
                    window.record(started, attempted);
                    return window
                        .retry(config, FitWorkLimit::Evaluations)
                        .map(FitAttempt::Deferred);
                }
                if attempted == config.fitting.maximum_evaluations {
                    // Retrying the same dense observation set can exhaust another
                    // full search. Wait until the observations present at this
                    // cut have passed their bounded availability window.
                    window.record(started, attempted);
                    return Ok(FitAttempt::Deferred(FitRetry {
                        limit: FitWorkLimit::FitEvaluations,
                        retry_at_monotonic: observation_deadline(
                            started,
                            config.observation_window_nanos,
                        )?,
                    }));
                }
                return Err(capacity(eew_source::SourceError::EvaluationBudgetExceeded));
            }
            Err(failure) => {
                return Err(match failure {
                    eew_source::SourceError::CapacityExceeded
                    | eew_source::SourceError::EvaluationBudgetExceeded
                    | eew_source::SourceError::DeadlineExceeded => capacity(failure),
                    _ => error(failure),
                });
            }
        };
        let summary = &mut self.state.output.summary;
        summary.evaluations = summary
            .evaluations
            .checked_add(result.evaluations)
            .ok_or_else(|| error("source work overflow"))?;
        if let Some(window) = &mut self.regional_work {
            window.record(started, result.evaluations);
        } else if summary.evaluations > config.maximum_total_evaluations {
            return Err(capacity(format!(
                "live source total work capacity: attempted cumulative {} evaluations, configured {}",
                summary.evaluations, config.maximum_total_evaluations
            )));
        }
        Ok(FitAttempt::Complete(result))
    }

    pub fn invalidate(&mut self) {
        self.invalidated = true;
    }
    pub fn retire_withdrawn(&mut self) {
        self.invalidated = true;
        self.withdrawal_already_published = true;
        self.published_heads.clear();
    }

    /// Capacity refusal is terminal for this finite track. Withdraw only the
    /// last returned current source bodies, including when an unsuccessful fit
    /// has already changed unpublished internal state. Native station/motion
    /// processing is independent. Integrity and authority-clock errors never
    /// enter this path.
    pub fn disable_after_capacity(
        &mut self,
        reason: &str,
        now: ClockReading,
    ) -> Result<Vec<ProductEnvelope>, crate::BackendError> {
        if self.disabled {
            return Ok(Vec::new());
        }
        let history: Vec<_> = self.published_heads.values().cloned().collect();
        let products = crate::live_station::motion::withdrawals(&history, now, reason)?;
        self.published_heads.clear();
        self.state.output.scheduled.clear();
        self.disabled = true;
        self.fit_retry = None;
        self.omitted_observation_deadline = None;
        self.fit_work_transition = None;
        self.summary.onsets.scientific_path_available = false;
        self.summary.onsets.scientific_path_unavailable_reason = Some(reason.to_owned());
        self.summary.source.enabled = false;
        self.summary.source.qualification = Some(format!(
            "{}; last successful source counters retained; source track disabled after resource capacity/deadline refusal: {reason}",
            self.summary
                .source
                .qualification
                .as_deref()
                .unwrap_or("source track")
        ));
        self.summary.active_hypotheses = 0;
        self.summary.withdrawn_products = self
            .summary
            .withdrawn_products
            .saturating_add(u64::try_from(products.len()).unwrap_or(u64::MAX));
        self.summary.published_products = self
            .summary
            .published_products
            .saturating_add(u64::try_from(products.len()).unwrap_or(u64::MAX));
        Ok(products)
    }
}

/// Returns the actual source lease for an item in an ordered regional cut.
/// The magnitude companion uses the exact same-cut source revision as its
/// monotonic lease authority. Its historical payload schema remains intact.
pub fn regional_publication_expiry(
    product: &ProductEnvelope,
    batch: &[ProductEnvelope],
) -> Result<MonotonicTimestamp, crate::BackendError> {
    let parent = if product.payload_schema_version == SOURCE_MAGNITUDE_SCHEMA {
        let id = product.payload["source_product_id"]
            .as_str()
            .ok_or_else(|| error("magnitude source identity missing"))?;
        let parent = batch
            .iter()
            .find(|parent| {
                parent.product_kind == ProductKind::SourceRevision
                    && parent.payload_schema_version == SourceRevisionV2::LIVE_SCHEMA
                    && parent.product_id.as_str() == id
                    && parent.revision == product.revision
                    && parent.lifecycle == product.lifecycle
            })
            .ok_or_else(|| error("magnitude lease has no source parent in same cut"))?;
        if parent.created_utc != product.created_utc || parent.expiry_utc != product.expiry_utc {
            return Err(error("magnitude lease differs from source parent"));
        }
        parent
    } else {
        product
    };
    serde_json::from_value(parent.payload["live_timing"]["expiry_monotonic"].clone()).map_err(error)
}

fn matches_publication_clock(
    product: &ProductEnvelope,
    completed: MonotonicTimestamp,
    now: ClockReading,
    created: UtcTimestamp,
) -> bool {
    product.created_utc.utc() == created
        && product.created_utc.utc() <= now.utc.utc()
        && completed <= now.monotonic
}

fn observation_deadline(
    completed: MonotonicTimestamp,
    window_nanos: u64,
) -> Result<MonotonicTimestamp, crate::BackendError> {
    completed
        .nanos()
        .checked_add(window_nanos)
        .map(MonotonicTimestamp::from_nanos)
        .ok_or_else(|| error("live observation lease overflow"))
}

fn capacity(reason: impl ToString) -> crate::BackendError {
    crate::BackendError::DevelopmentSourceCapacity {
        reason: reason.to_string(),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use eew_protocol::{BuildIdentity, OpaqueId, Revision};
    use std::error::Error;

    fn fixture_config() -> Result<SystemSourceConfig, Box<dyn Error>> {
        Ok(SystemSourceConfig {
            source: super::super::HistoricalSourceConfig {
                fitting: eew_source::SourceConfig {
                    model: eew_products::arrival::VelocityModel::new("authored/1", 6.0, 3.5, 0.1)?,
                    grid: eew_products::grid::Grid::new(
                        "authored", 33.5, 34.5, -118.5, -117.5, 21, 21,
                    )?,
                    fixed_depth_km: 10.0,
                    additional_depths_km: Vec::new(),
                    residual_tolerance_s: 0.3,
                    minimum_stations: 4,
                    maximum_hypotheses: 4,
                    maximum_observations: 64,
                    maximum_distance_km: 200.0,
                    refinement_rounds: 3,
                    maximum_evaluations: 2_000_000,
                    search_strategy: eew_source::SearchStrategy::CoarseConsensusV1,
                },
                availability_delay_nanos: 0,
                observation_window_nanos: 30_000_000_000,
                event_lease_nanos: 15_000_000_000,
                maximum_updates: 64,
                maximum_total_evaluations: 20_000_000,
                ground_motion: None,
                intensity: None,
            },
            indeterminate_phase: super::super::IndeterminatePhasePolicy::Exclude,
        })
    }

    fn add_fixture_p_support(
        publisher: &mut Publisher,
        first_id: usize,
        onset_utc: UtcTimestamp,
        expires_monotonic: u64,
    ) -> Result<(), Box<dyn Error>> {
        for (station, (lat, lon)) in [
            (33.95, -118.05),
            (33.95, -117.95),
            (34.05, -118.05),
            (34.05, -117.95),
        ]
        .into_iter()
        .enumerate()
        {
            let id = format!("{:064x}", first_id + station);
            publisher.state.inputs.insert(
                id.clone(),
                InputProvenance {
                    original_id: id.clone(),
                    lineage: Vec::new(),
                    payload: serde_json::json!({"reference_id":id}),
                    expires_monotonic: Some(MonotonicTimestamp::from_nanos(expires_monotonic)),
                },
            );
            publisher.state.observations.push(Observation {
                id,
                station_id: format!("XF.R{station}"),
                onset_utc,
                phase: Phase::P,
                receiver: GeoPoint::new(lat, lon, 0.0)?,
            });
        }
        Ok(())
    }

    pub(crate) fn regional_desktop_fixture(
        clock: &ManualClock,
    ) -> Result<(Publisher, Vec<ProductEnvelope>), Box<dyn Error>> {
        let config = fixture_config()?;
        let start = clock.now()?.utc.utc();
        let detectors = [
            (
                SeedLinkStationKey::new("XF", "R0")?,
                StationDetectorConfiguration {
                    configuration_sha256: Sha256Hex::parse(&"a".repeat(64))?,
                    response_profile: ResponseCorrectionProfile::CompensatedAnchorV5,
                },
            ),
            (
                SeedLinkStationKey::new("XF", "R1")?,
                StationDetectorConfiguration {
                    configuration_sha256: Sha256Hex::parse(&"b".repeat(64))?,
                    response_profile: ResponseCorrectionProfile::NyquistRegularizedV6,
                },
            ),
        ]
        .into_iter()
        .collect();
        let mut publisher = Publisher::new_regional_station_scoped_with_local_magnitude(
            &crate::test_support::producer(),
            &serde_json::to_vec(&config)?,
            "regional.desktop.test",
            start,
            detectors,
        )?;
        clock.advance(eew_domain::DurationNanos::from_nanos(5_000_000_000))?;
        let now = clock.now()?;
        add_fixture_p_support(
            &mut publisher,
            1,
            now.utc.utc(),
            now.monotonic.nanos() + config.source.observation_window_nanos,
        )?;
        let fit = eew_source::associate(&publisher.state.observations, &config.source.fitting)?;
        assert_eq!(fit.hypotheses.len(), 1);
        publisher.state.actual_clock = Some(now);
        publisher
            .state
            .revise(fit.hypotheses, now.monotonic.nanos())?;
        let batch = publisher.update(&[], clock)?;
        assert_eq!(batch.len(), 5, "{batch:?}");
        Ok((publisher, batch))
    }

    pub(crate) fn revise_regional_desktop_fixture(
        publisher: &mut Publisher,
        clock: &ManualClock,
    ) -> Result<Vec<ProductEnvelope>, Box<dyn Error>> {
        clock.advance(eew_domain::DurationNanos::from_nanos(100_000_000))?;
        let now = clock.now()?;
        let mut fit = publisher
            .state
            .active
            .values()
            .next()
            .ok_or("original fit")?
            .fit
            .clone();
        fit.origin_utc = UtcTimestamp::from_unix_nanos(fit.origin_utc.unix_nanos() + 1_000_000)?;
        publisher.state.actual_clock = Some(now);
        publisher.state.revise(vec![fit], now.monotonic.nanos())?;
        Ok(publisher.update(&[], clock)?)
    }

    #[test]
    fn regional_fit_uses_remaining_work_and_recovers_it_at_the_window_boundary()
    -> Result<(), Box<dyn Error>> {
        let producer = crate::test_support::producer();
        let origin = UtcTimestamp::from_unix_nanos(1_800_000_000_000_000_000)?;
        let observations = [
            (33.8, -118.2),
            (33.8, -117.8),
            (34.2, -118.2),
            (34.2, -117.8),
        ]
        .into_iter()
        .enumerate()
        .map(|(index, (latitude, longitude))| {
            let id = format!("authored-{index}");
            Ok(Observation {
                id: id.clone(),
                station_id: id,
                onset_utc: origin,
                phase: Phase::P,
                receiver: GeoPoint::new(latitude, longitude, 0.0)?,
            })
        })
        .collect::<Result<Vec<_>, Box<dyn Error>>>()?;
        let mut config = fixture_config()?;
        let reference = eew_source::associate(&observations, &config.source.fitting)?;
        assert!(reference.evaluations > 1);
        config.source.maximum_updates = 2;
        config.source.maximum_total_evaluations = reference.evaluations + 1;
        let bytes = serde_json::to_vec(&config)?;
        let mut regional = Publisher::new_regional(&producer, &bytes, "regional.work", origin)?;
        let mut legacy = Publisher::new(&producer, &bytes, "regional.work", origin)?;
        regional.state.observations.clone_from(&observations);
        legacy.state.observations = observations;

        let window = config.source.observation_window_nanos;
        let fit = |owner: &mut Publisher, nanos| {
            owner.fit_observations(
                MonotonicTimestamp::from_nanos(nanos),
                Instant::now() + COMPUTE_BUDGET,
            )
        };
        let complete = FitAttempt::Complete(reference.clone());
        assert_eq!(fit(&mut regional, 0)?, complete);
        let at_boundary = MonotonicTimestamp::from_nanos(window);
        assert_eq!(
            fit(&mut regional, window - 1)?,
            FitAttempt::Deferred(FitRetry {
                limit: FitWorkLimit::Evaluations,
                retry_at_monotonic: at_boundary,
            })
        );
        assert_eq!(
            regional
                .regional_work
                .as_ref()
                .ok_or("work window")?
                .evaluations,
            reference.evaluations + 1
        );
        assert_eq!(
            regional.state.output.summary.evaluations,
            reference.evaluations
        );
        for ordinal in 1..=3 {
            assert_eq!(fit(&mut regional, window * ordinal)?, complete);
        }
        assert_eq!(
            regional.state.output.summary.evaluations,
            reference.evaluations * 4
        );
        assert_eq!(
            regional
                .regional_work
                .as_ref()
                .ok_or("work window")?
                .updates
                .len(),
            1
        );

        assert_eq!(fit(&mut legacy, 0)?, complete);
        assert!(
            fit(&mut legacy, window)
                .expect_err("legacy budget remains cumulative")
                .to_string()
                .contains("attempted cumulative")
        );
        config.source.maximum_total_evaluations = 1;
        let mut undersized = Publisher::new_regional(
            &producer,
            &serde_json::to_vec(&config)?,
            "regional.undersized",
            origin,
        )?;
        undersized
            .state
            .observations
            .clone_from(&legacy.state.observations);
        assert!(matches!(
            fit(&mut undersized, 0),
            Err(crate::BackendError::DevelopmentSourceCapacity { .. })
        ));
        Ok(())
    }

    #[test]
    fn regional_single_fit_exhaustion_withdraws_and_retries_fresh_support()
    -> Result<(), Box<dyn Error>> {
        use eew_domain::{DurationNanos, ServerReceiptTimestamp};

        let producer = crate::test_support::producer();
        let start = UtcTimestamp::from_unix_nanos(1_800_000_000_000_000_000)?;
        let clock = ManualClock::new(
            ServerReceiptTimestamp::new(start),
            MonotonicTimestamp::from_nanos(0),
        );
        let mut config = fixture_config()?;
        let window = config.source.observation_window_nanos;
        let ready_at = 5_000_000_000;
        let overrun_at = ready_at + 1_000_000_000;
        let retry_at = overrun_at + window;
        clock.advance(DurationNanos::from_nanos(ready_at))?;

        let mut reference = Publisher::new_regional(
            &producer,
            &serde_json::to_vec(&config)?,
            "regional.fit-reference",
            start,
        )?;
        add_fixture_p_support(&mut reference, 1, clock.now()?.utc.utc(), ready_at + window)?;
        let work = eew_source::associate(&reference.state.observations, &config.source.fitting)?;
        assert_eq!(work.hypotheses.len(), 1);
        config.source.fitting.maximum_evaluations = work.evaluations;
        assert!(config.source.maximum_total_evaluations >= work.evaluations * 2);

        let mut publisher = Publisher::new_regional(
            &producer,
            &serde_json::to_vec(&config)?,
            "regional.single-fit",
            start,
        )?;
        add_fixture_p_support(&mut publisher, 1, clock.now()?.utc.utc(), ready_at + window)?;
        publisher.state.actual_clock = Some(clock.now()?);
        let FitAttempt::Complete(first) =
            publisher.fit_observations(clock.now()?.monotonic, Instant::now() + COMPUTE_BUDGET)?
        else {
            return Err("initial four-station fit unexpectedly deferred".into());
        };
        publisher.state.revise(first.hypotheses, ready_at)?;
        let initial = publisher.update(&[], &clock)?;
        assert_eq!(initial.len(), 4);

        clock.advance(DurationNanos::from_nanos(1_000_000_000))?;
        let evicted = publisher.state.observations[0].id.clone();
        publisher
            .state
            .inputs
            .get_mut(&evicted)
            .ok_or("original support")?
            .expires_monotonic = Some(clock.now()?.monotonic);
        add_fixture_p_support(&mut publisher, 5, clock.now()?.utc.utc(), retry_at)?;
        let withdrawn = publisher.update(&[], &clock)?;
        assert_eq!(withdrawn.len(), initial.len());
        for product in withdrawn {
            let previous = initial
                .iter()
                .find(|head| head.product_id == product.product_id)
                .ok_or("original source head")?;
            assert_eq!(previous.revision.next(), Some(product.revision));
            assert_eq!(product.lifecycle, Lifecycle::Cancelled);
        }
        let retry = FitRetry {
            limit: FitWorkLimit::FitEvaluations,
            retry_at_monotonic: MonotonicTimestamp::from_nanos(retry_at),
        };
        assert_eq!(
            publisher.take_fit_work_transition(),
            Some(FitWorkTransition::Deferred(retry))
        );
        assert_eq!(publisher.fit_retry(), Some(retry));
        assert!(!publisher.summary.onsets.scientific_path_available);
        assert_eq!(
            publisher
                .regional_work
                .as_ref()
                .ok_or("regional work")?
                .evaluations,
            work.evaluations * 2,
        );

        let fresh_at = overrun_at + 9_000_000_000;
        clock.advance(DurationNanos::from_nanos(9_000_000_000))?;
        let fresh_onset = clock.now()?.utc.utc();
        add_fixture_p_support(&mut publisher, 9, fresh_onset, fresh_at + window)?;
        clock.advance(DurationNanos::from_nanos(retry_at - fresh_at - 1))?;
        assert!(publisher.update(&[], &clock)?.is_empty());
        assert_eq!(publisher.fit_retry(), Some(retry));
        assert_eq!(publisher.take_fit_work_transition(), None);
        clock.advance(DurationNanos::from_nanos(1))?;
        let resumed = publisher.update(&[], &clock)?;
        assert_eq!(
            publisher.take_fit_work_transition(),
            Some(FitWorkTransition::Resumed)
        );
        assert_eq!(publisher.fit_retry(), None);
        assert!(publisher.summary.onsets.scientific_path_available);
        assert_eq!(resumed.len(), 4);
        assert!(resumed.iter().all(|head| {
            head.lifecycle.is_current()
                && initial
                    .iter()
                    .all(|original| original.product_id != head.product_id)
        }));
        assert_eq!(publisher.state.observations.len(), 4);
        assert!(
            publisher
                .state
                .observations
                .iter()
                .all(|obs| obs.onset_utc == fresh_onset)
        );
        assert_eq!(
            publisher
                .regional_work
                .as_ref()
                .ok_or("recovered regional work")?
                .evaluations,
            work.evaluations,
        );
        Ok(())
    }

    #[test]
    fn regional_work_window_charges_zero_cost_updates_and_exact_evaluation_limit()
    -> Result<(), Box<dyn Error>> {
        let mut config = fixture_config()?.source;
        config.maximum_updates = 2;
        config.maximum_total_evaluations = 7;
        config.fitting.maximum_evaluations = 5;
        let mut work = FittingWorkWindow::default();
        let first = MonotonicTimestamp::from_nanos(0);
        let inside = MonotonicTimestamp::from_nanos(config.observation_window_nanos - 1);
        let boundary = MonotonicTimestamp::from_nanos(config.observation_window_nanos);
        assert_eq!(work.allowance(first, &config)?, WorkAllowance::Granted(5));
        work.record(first, 0);
        assert_eq!(work.allowance(inside, &config)?, WorkAllowance::Granted(5));
        work.record(inside, 5);
        assert_eq!(
            work.allowance(inside, &config)?,
            WorkAllowance::Deferred(FitRetry {
                limit: FitWorkLimit::Updates,
                retry_at_monotonic: boundary,
            })
        );
        assert_eq!(
            work.allowance(boundary, &config)?,
            WorkAllowance::Granted(2)
        );
        let mut exhausted = FittingWorkWindow::default();
        config.maximum_total_evaluations = 5;
        exhausted.record(first, 0);
        exhausted.record(inside, 5);
        config.maximum_updates = 3;
        assert_eq!(
            exhausted.allowance(inside, &config)?,
            WorkAllowance::Deferred(FitRetry {
                limit: FitWorkLimit::Evaluations,
                retry_at_monotonic: MonotonicTimestamp::from_nanos(
                    inside.nanos() + config.observation_window_nanos
                ),
            })
        );
        Ok(())
    }

    #[test]
    fn regional_station_loss_closes_only_hypotheses_that_used_its_observations()
    -> Result<(), Box<dyn Error>> {
        use eew_domain::{DurationNanos, ServerReceiptTimestamp};

        let config = fixture_config()?;
        let producer = crate::test_support::producer();
        let start = UtcTimestamp::from_unix_nanos(1_800_000_000_000_000_000)?;
        let clock = ManualClock::new(
            ServerReceiptTimestamp::new(start),
            MonotonicTimestamp::from_nanos(0),
        );
        let mut publisher = Publisher::new_regional(
            &producer,
            &serde_json::to_vec(&config)?,
            "regional.station-loss",
            start,
        )?;
        let ready_at = 25_000_000_000;
        let lease = MonotonicTimestamp::from_nanos(ready_at + 30_000_000_000);
        let mut event_inputs = [Vec::new(), Vec::new()];
        for (index, (latitude, offset)) in [(33.85, 1_000_000_000), (34.15, 21_000_000_000)]
            .into_iter()
            .enumerate()
        {
            let source = GeoPoint::new(latitude, -118.0, 10.0)?;
            for (station, (lat, lon)) in [
                (latitude - 0.06, -118.06),
                (latitude - 0.06, -117.94),
                (latitude + 0.06, -118.06),
                (latitude + 0.06, -117.94),
            ]
            .into_iter()
            .enumerate()
            {
                let id = format!("{:064x}", 1 + index * 4 + station);
                let station_id = format!("XF.S{index}{station}");
                let receiver = GeoPoint::new(lat, lon, 0.0)?;
                let travel =
                    config
                        .source
                        .fitting
                        .model
                        .travel_time_s(Phase::P, &source, &receiver);
                let arrival =
                    offset + i64::try_from(Duration::try_from_secs_f64(travel)?.as_nanos())?;
                publisher.state.observations.push(Observation {
                    id: id.clone(),
                    station_id,
                    onset_utc: UtcTimestamp::from_unix_nanos(start.unix_nanos() + arrival)?,
                    phase: Phase::P,
                    receiver,
                });
                event_inputs[index].push(id.clone());
                publisher.state.inputs.insert(
                    id.clone(),
                    InputProvenance {
                        original_id: id,
                        lineage: Vec::new(),
                        payload: serde_json::json!({"basis": "authored observation"}),
                        expires_monotonic: Some(lease),
                    },
                );
            }
        }

        clock.advance(DurationNanos::from_nanos(ready_at))?;
        let reading = clock.now()?;
        publisher.state.actual_clock = Some(reading);
        let FitAttempt::Complete(fitted) =
            publisher.fit_observations(reading.monotonic, Instant::now() + COMPUTE_BUDGET)?
        else {
            return Err("authored fit unexpectedly deferred".into());
        };
        assert_eq!(fitted.hypotheses.len(), 2);
        let lost = fitted
            .hypotheses
            .iter()
            .find(|fit| fit.observation_ids == event_inputs[0])
            .ok_or("authored hypothesis using station XF.S00")?
            .clone();
        publisher.state.revise(fitted.hypotheses, ready_at)?;
        let published = publisher.update(&[], &clock)?;
        assert_eq!(publisher.summary.active_hypotheses, 2);
        let lost_sequence = publisher
            .state
            .active
            .iter()
            .find(|(_, track)| track.fit == lost)
            .ok_or("lost source")?
            .0;
        let kept_sequence = publisher
            .state
            .active
            .iter()
            .find(|(_, track)| track.fit.observation_ids == event_inputs[1])
            .ok_or("independent source")?
            .0;
        let kept_sequence = *kept_sequence;
        let lost_suffix = format!(".{lost_sequence}.");
        let kept_suffix = format!(".{kept_sequence}.");
        let expected = published
            .iter()
            .filter(|product| product.product_id.as_str().contains(&lost_suffix))
            .map(|product| (product.product_id.clone(), product.revision))
            .collect::<BTreeMap<_, _>>();
        let kept = publisher
            .published_heads
            .iter()
            .filter(|(id, _)| id.as_str().contains(&kept_suffix))
            .map(|(id, product)| (id.clone(), product.clone()))
            .collect::<BTreeMap<_, _>>();
        assert_eq!(expected.len(), 4);
        assert_eq!(kept.len(), 4);

        clock.advance(DurationNanos::from_nanos(1_000_000))?;
        let stations = [
            SeedLinkStationKey::new("XF", "S00")?,
            SeedLinkStationKey::new("XF", "S01")?,
        ];
        let terminal = publisher.reset_stations(&stations, &clock)?;
        assert_eq!(terminal.len(), expected.len());
        for product in terminal {
            assert_eq!(product.lifecycle, Lifecycle::Cancelled);
            assert_eq!(expected[&product.product_id].next(), Some(product.revision));
        }
        assert_eq!(publisher.published_heads, kept);
        assert_eq!(publisher.summary.active_hypotheses, 1);
        assert_eq!(
            publisher.state.active[&kept_sequence]
                .record
                .identity
                .revision,
            1
        );
        assert_eq!(publisher.state.observations.len(), 6);
        assert!(!publisher.state.inputs.contains_key(&event_inputs[0][0]));
        assert!(!publisher.state.inputs.contains_key(&event_inputs[0][1]));
        assert!(publisher.reset_stations(&stations, &clock)?.is_empty());
        assert_eq!(publisher.published_heads, kept);
        Ok(())
    }

    #[test]
    fn regional_work_deferral_closes_old_heads_and_refits_only_current_observations()
    -> Result<(), Box<dyn Error>> {
        use eew_domain::{DurationNanos, ServerReceiptTimestamp};

        let mut config = fixture_config()?;
        config.source.maximum_updates = 1;
        let window = config.source.observation_window_nanos;
        let start = UtcTimestamp::from_unix_nanos(1_800_000_000_000_000_000)?;
        let clock = ManualClock::new(
            ServerReceiptTimestamp::new(start),
            MonotonicTimestamp::from_nanos(0),
        );
        let mut publisher = Publisher::new_regional(
            &crate::test_support::producer(),
            &serde_json::to_vec(&config)?,
            "regional.work-deferral",
            start,
        )?;
        let ready_at = 5_000_000_000;
        let retry_at = ready_at + window;
        clock.advance(DurationNanos::from_nanos(ready_at))?;
        add_fixture_p_support(&mut publisher, 1, clock.now()?.utc.utc(), retry_at)?;
        publisher.state.actual_clock = Some(clock.now()?);
        let FitAttempt::Complete(initial) =
            publisher.fit_observations(clock.now()?.monotonic, Instant::now() + COMPUTE_BUDGET)?
        else {
            return Err("initial fit unexpectedly deferred".into());
        };
        assert_eq!(initial.hypotheses.len(), 1);
        publisher.state.revise(initial.hypotheses, ready_at)?;
        let initial = publisher.update(&[], &clock)?;
        assert_eq!(initial.len(), 4);

        clock.advance(DurationNanos::from_nanos(1_000_000_000))?;
        let age_out = publisher.state.observations[0].id.clone();
        publisher
            .state
            .inputs
            .get_mut(&age_out)
            .ok_or("initial support")?
            .expires_monotonic = Some(clock.now()?.monotonic);
        let withdrawn = publisher.update(&[], &clock)?;
        assert_eq!(withdrawn.len(), initial.len());
        for product in withdrawn {
            let old = initial
                .iter()
                .find(|old| old.product_id == product.product_id)
                .ok_or("missing original source head")?;
            assert_eq!(old.revision.next(), Some(product.revision));
            assert_eq!(product.lifecycle, Lifecycle::Cancelled);
        }
        let retry = FitRetry {
            limit: FitWorkLimit::Updates,
            retry_at_monotonic: MonotonicTimestamp::from_nanos(retry_at),
        };
        assert_eq!(
            publisher.take_fit_work_transition(),
            Some(FitWorkTransition::Deferred(retry))
        );
        assert!(!publisher.summary.onsets.scientific_path_available);
        assert!(publisher.published_heads.is_empty());

        clock.advance(DurationNanos::from_nanos(9_000_000_000))?;
        add_fixture_p_support(
            &mut publisher,
            5,
            clock.now()?.utc.utc(),
            retry_at + 10_000_000_000,
        )?;
        clock.advance(DurationNanos::from_nanos(window - 10_000_000_001))?;
        assert!(publisher.update(&[], &clock)?.is_empty());
        assert_eq!(publisher.fit_retry(), Some(retry));
        assert_eq!(publisher.take_fit_work_transition(), None);
        clock.advance(DurationNanos::from_nanos(1))?;
        let resumed = publisher.update(&[], &clock)?;
        assert_eq!(
            publisher.take_fit_work_transition(),
            Some(FitWorkTransition::Resumed)
        );
        assert_eq!(publisher.fit_retry(), None);
        assert!(publisher.summary.onsets.scientific_path_available);
        assert_eq!(resumed.len(), 4);
        assert!(resumed.iter().all(|item| {
            item.lifecycle.is_current()
                && initial.iter().all(|old| old.product_id != item.product_id)
        }));
        assert!(publisher.state.active.values().all(|track| {
            track.fit.observation_ids == (5..9).map(|id| format!("{id:064x}")).collect::<Vec<_>>()
        }));
        Ok(())
    }

    #[test]
    fn regional_receiver_pause_closes_source_and_fences_pre_cut_parents()
    -> Result<(), Box<dyn Error>> {
        use eew_domain::{DurationNanos, ServerReceiptTimestamp};

        let config = fixture_config()?;
        let start = UtcTimestamp::from_unix_nanos(1_800_000_000_000_000_000)?;
        let clock = ManualClock::new(
            ServerReceiptTimestamp::new(start),
            MonotonicTimestamp::from_nanos(0),
        );
        let mut publisher = Publisher::new_regional(
            &crate::test_support::producer(),
            &serde_json::to_vec(&config)?,
            "regional.receiver-deferral",
            start,
        )?;
        let initial_lease = config.source.observation_window_nanos;
        add_fixture_p_support(&mut publisher, 1, start, initial_lease)?;
        publisher.state.actual_clock = Some(clock.now()?);
        let FitAttempt::Complete(fit) =
            publisher.fit_observations(clock.now()?.monotonic, Instant::now() + COMPUTE_BUDGET)?
        else {
            return Err("fixture source fit deferred".into());
        };
        assert_eq!(fit.hypotheses.len(), 1);
        publisher.state.revise(fit.hypotheses, 0)?;
        let heads = publisher.update(&[], &clock)?;
        assert_eq!(heads.len(), 4);

        clock.advance(DurationNanos::from_nanos(1))?;
        let cut = MonotonicTimestamp::from_nanos(initial_lease + 1);
        let retry = FitRetry {
            limit: FitWorkLimit::ReceiverEpochs,
            retry_at_monotonic: cut,
        };
        publisher.receiver_retry = Some(retry);
        publisher.receiver_reoffer_at = Some(cut);
        let closed = publisher.update(&[], &clock)?;
        assert_eq!(
            publisher.take_fit_work_transition(),
            Some(FitWorkTransition::Deferred(retry))
        );
        assert_eq!(closed.len(), heads.len());
        for head in &heads {
            assert!(closed.iter().any(|terminal| {
                terminal.product_id == head.product_id
                    && Some(terminal.revision) == head.revision.next()
                    && terminal.lifecycle == Lifecycle::Cancelled
            }));
        }

        clock.advance(DurationNanos::from_nanos(initial_lease - 1))?;
        assert!(publisher.update(&[], &clock)?.is_empty());
        assert_eq!(publisher.fit_retry(), Some(retry));
        let before = clock.now()?.monotonic;
        assert!(!publisher.regional_witness_room(
            FitWorkLimit::CandidateWitnesses,
            false,
            before,
            before
        )?);
        clock.advance(DurationNanos::from_nanos(1))?;
        assert!(publisher.update(&[], &clock)?.is_empty());
        assert_eq!(
            publisher.take_fit_work_transition(),
            Some(FitWorkTransition::Resumed)
        );
        assert!(!publisher.regional_witness_room(
            FitWorkLimit::PickWitnesses,
            false,
            before,
            cut
        )?);
        assert!(publisher.regional_witness_room(FitWorkLimit::PickWitnesses, false, cut, cut)?);
        assert_eq!(
            publisher.availability_refusals.before_source_recovery,
            Some(2)
        );
        assert!(publisher.state.observations.is_empty());
        Ok(())
    }

    #[test]
    fn regional_observation_overflow_waits_for_last_omission_before_quiet_recovery()
    -> Result<(), Box<dyn Error>> {
        use eew_domain::{DurationNanos, ServerReceiptTimestamp};

        let mut config = fixture_config()?;
        config.source.fitting.maximum_observations = 4;
        let window = config.source.observation_window_nanos;
        let start = UtcTimestamp::from_unix_nanos(1_800_000_000_000_000_000)?;
        let clock = ManualClock::new(
            ServerReceiptTimestamp::new(start),
            MonotonicTimestamp::from_nanos(0),
        );
        let mut publisher = Publisher::new_regional(
            &crate::test_support::producer(),
            &serde_json::to_vec(&config)?,
            "regional.observation-overflow",
            start,
        )?;
        let advance = |to| -> Result<ClockReading, Box<dyn Error>> {
            let now = clock.now()?.monotonic.nanos();
            clock.advance(DurationNanos::from_nanos(to - now))?;
            Ok(clock.now()?)
        };
        let ready_at = 5_000_000_000;
        let ready = advance(ready_at)?;
        add_fixture_p_support(&mut publisher, 1, ready.utc.utc(), ready_at + window)?;
        publisher.state.actual_clock = Some(ready);
        let FitAttempt::Complete(initial) =
            publisher.fit_observations(ready.monotonic, Instant::now() + COMPUTE_BUDGET)?
        else {
            return Err("initial source fit deferred".into());
        };
        publisher.state.revise(initial.hypotheses, ready_at)?;
        let heads = publisher.update(&[], &clock)?;
        assert_eq!(heads.len(), 4);
        assert!(heads.iter().all(|head| head.lifecycle.is_current()));

        let mut retry = None;
        for (offset, delivery) in [6_000_000_000, 8_000_000_000].into_iter().enumerate() {
            let reading = advance(delivery)?;
            let deadline = observation_deadline(reading.monotonic, window)?;
            assert!(publisher.regional_observations_full());
            publisher.omit_observation(deadline)?;
            assert_eq!(publisher.state.observations.len(), 4);
            let products = publisher.update(&[], &clock)?;
            if offset == 0 {
                assert_eq!(products.len(), heads.len());
                for head in &heads {
                    assert!(products.iter().any(|closed| {
                        closed.product_id == head.product_id
                            && Some(closed.revision) == head.revision.next()
                            && closed.lifecycle == Lifecycle::Cancelled
                    }));
                }
            } else {
                assert!(products.is_empty());
            }
            retry = Some(FitRetry {
                limit: FitWorkLimit::Observations,
                retry_at_monotonic: deadline,
            });
            assert_eq!(
                publisher.take_fit_work_transition(),
                retry.map(FitWorkTransition::Deferred)
            );
        }
        let retry = retry.ok_or("missing observation retry")?;
        assert_eq!(
            publisher.summary.source.observation_capacity_refusals,
            Some(2)
        );
        assert!(!publisher.summary.onsets.scientific_path_available);
        assert!(publisher.published_heads.is_empty());
        let accumulated_cost = publisher.summary.source.evaluations;
        let previously_scheduled = 6_000_000_000 + window;
        let fresh = advance(previously_scheduled)?;
        assert!(publisher.update(&[], &clock)?.is_empty());
        assert!(publisher.state.observations.is_empty());
        assert_eq!(publisher.fit_retry(), Some(retry));
        assert!(!publisher.regional_observations_full());
        add_fixture_p_support(
            &mut publisher,
            5,
            fresh.utc.utc(),
            previously_scheduled + window,
        )?;
        advance(retry.retry_at_monotonic.nanos() - 1)?;
        assert!(publisher.update(&[], &clock)?.is_empty());
        assert_eq!(publisher.summary.source.evaluations, accumulated_cost);
        assert_eq!(publisher.take_fit_work_transition(), None);

        advance(retry.retry_at_monotonic.nanos())?;
        let resumed = publisher.update(&[], &clock)?;
        assert_eq!(
            publisher.take_fit_work_transition(),
            Some(FitWorkTransition::Resumed)
        );
        assert_eq!(publisher.fit_retry(), None);
        assert!(publisher.summary.onsets.scientific_path_available);
        assert_eq!(resumed.len(), heads.len());
        assert!(resumed.iter().all(|head| {
            head.lifecycle.is_current() && heads.iter().all(|old| old.product_id != head.product_id)
        }));
        assert!(publisher.state.active.values().all(|track| {
            track.fit.observation_ids == (5..9).map(|id| format!("{id:064x}")).collect::<Vec<_>>()
        }));
        Ok(())
    }

    #[test]
    fn capacity_withdrawal_uses_the_last_returned_body_and_never_pending_work()
    -> Result<(), Box<dyn Error>> {
        let producer = ProducerIdentity {
            component: "source-track-test".to_owned(),
            build: BuildIdentity {
                build_id: OpaqueId::new("build_id", "source-track-test")?,
                commit_sha: "0".repeat(40),
                version: "test".to_owned(),
                target: "authored".to_owned(),
                dirty: true,
            },
            configuration_sha256: Sha256Hex::parse(&"0".repeat(64))?,
        };
        let config = fixture_config()?;
        let origin = UtcTimestamp::from_unix_nanos(1_800_000_000_000_000_000)?;
        let mut publisher = Publisher::new(
            &producer,
            &serde_json::to_vec(&config)?,
            "authored.source-refusal",
            origin,
        )?;
        // An authored valid source envelope stands in for an already returned
        // body. This tests recovery ownership, not fitting or native picking.
        let scenario = crate::scenario::BundledScenario::build(
            &publisher.state.producer,
            ProtocolTimestamp::from_utc(origin),
        )?;
        let original = scenario
            .due_through(u64::MAX)
            .into_iter()
            .find(|p| {
                p.envelope.product_kind == ProductKind::SourceRevision
                    && p.envelope.lifecycle == Lifecycle::Active
            })
            .ok_or("authored current source")?
            .envelope
            .clone();
        original.validate()?;
        publisher
            .published_heads
            .insert(original.product_id.clone(), original.clone());
        let mut pending = original.clone();
        pending.revision = Revision::new(99)?;
        pending.status_reason = Some("unreturned work from a failed update".to_owned());
        publisher.state.output.scheduled.push(ScheduledProduct {
            at_ns: 1,
            operation: Operation::Upsert,
            envelope: pending,
        });
        let now = ClockReading {
            utc: eew_domain::ServerReceiptTimestamp::new(origin),
            monotonic: MonotonicTimestamp::from_nanos(10),
        };
        let changes = publisher.disable_after_capacity("authored source work capacity", now)?;
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].product_id, original.product_id);
        assert_eq!(
            changes[0].revision,
            original.revision.next().ok_or("revision")?
        );
        assert_eq!(changes[0].payload, original.payload);
        assert_eq!(changes[0].producer, original.producer);
        assert_eq!(changes[0].lineage, original.lineage);
        assert_eq!(changes[0].lifecycle, Lifecycle::Expired);
        assert!(publisher.state.output.scheduled.is_empty());
        assert!(!publisher.summary.source.enabled);
        assert!(!publisher.summary.onsets.scientific_path_available);
        assert!(
            publisher
                .summary
                .onsets
                .scientific_path_unavailable_reason
                .is_some()
        );
        assert!(
            publisher
                .disable_after_capacity("repeated refusal", now)?
                .is_empty()
        );
        let clock = eew_core::ManualClock::new(now.utc, now.monotonic);
        assert!(publisher.update(&[], &clock)?.is_empty());
        Ok(())
    }

    #[test]
    fn recorded_station_configuration_checks_original_picks_and_scopes_loss()
    -> Result<(), Box<dyn Error>> {
        use eew_domain::{DurationNanos, ServerReceiptTimestamp};
        use eew_protocol::Revision;

        let producer = crate::test_support::producer();
        let origin = UtcTimestamp::from_unix_nanos(1_800_000_000_000_000_000)?;
        let clock = ManualClock::new(
            ServerReceiptTimestamp::new(origin),
            MonotonicTimestamp::from_nanos(0),
        );
        let bytes = serde_json::to_vec(&fixture_config()?)?;
        let affected = SeedLinkStationKey::new("XF", "FIRST")?;
        let healthy = SeedLinkStationKey::new("XF", "OTHER")?;
        let first_hash = Sha256Hex::parse(&"a".repeat(64))?;
        let other_hash = Sha256Hex::parse(&"b".repeat(64))?;
        let first_configuration = StationDetectorConfiguration {
            configuration_sha256: first_hash,
            response_profile: ResponseCorrectionProfile::CompensatedAnchorV5,
        };
        let other_configuration = StationDetectorConfiguration {
            configuration_sha256: other_hash,
            response_profile: ResponseCorrectionProfile::NyquistRegularizedV6,
        };
        let scenario = crate::scenario::BundledScenario::build(
            &producer,
            ProtocolTimestamp::from_utc(origin),
        )?;
        let mut candidate_template = None;
        let mut pick_template = None;
        for item in scenario.due_through(u64::MAX) {
            match item.envelope.product_kind {
                ProductKind::DetectionObservation => {
                    candidate_template = Some(serde_json::from_value::<DetectionCandidate>(
                        item.envelope.payload.clone(),
                    )?);
                }
                ProductKind::PhasePick => {
                    pick_template = Some(serde_json::from_value::<PhasePick>(
                        item.envelope.payload.clone(),
                    )?);
                }
                _ => {}
            }
        }
        let candidate_template = candidate_template.ok_or("authored candidate")?;
        let pick_template = pick_template.ok_or("authored pick")?;
        let parents = |station: &SeedLinkStationKey,
                       configuration: &StationDetectorConfiguration,
                       ordinal: u8|
         -> Result<[ProductEnvelope; 2], Box<dyn Error>> {
            let mut original = producer.clone();
            original.configuration_sha256 = configuration.configuration_sha256;
            let mut candidate = candidate_template.clone();
            candidate.candidate_id = format!("authority.{}.{ordinal}", station.station());
            candidate.stream.station = station.station().to_owned();
            candidate.stream.contributing_sources = ["Z", "N", "E"]
                .into_iter()
                .map(|channel| format!("FDSN:XF_{}_00_H_H_{channel}", station.station()))
                .collect();
            candidate.stream.canonical_source = candidate.stream.contributing_sources[0].clone();
            candidate.lineage.response_corrected = true;
            candidate.lineage.pipeline_identity =
                configuration.response_profile.identity().to_owned();
            let mut pick = pick_template.clone();
            pick.candidate_id.clone_from(&candidate.candidate_id);
            pick.pick_id = format!("{}.pick", candidate.candidate_id);
            let created = ProtocolTimestamp::from_utc(candidate.created_at_utc);
            Ok([
                eew_station::envelope::candidate_envelope(
                    &original,
                    created,
                    Revision::FIRST,
                    &candidate,
                )?,
                eew_station::envelope::pick_envelope(&original, created, Revision::FIRST, &pick)?,
            ])
        };

        let configurations = BTreeMap::from([
            (affected.clone(), first_configuration),
            (healthy.clone(), other_configuration),
        ]);
        let mut publisher = Publisher::new_recorded_station_scoped(
            &producer,
            &bytes,
            "recorded.station.test",
            origin,
            configurations.clone(),
        )?;
        let mut regional = Publisher::new_regional_station_scoped(
            &producer,
            &bytes,
            "regional.station.test",
            origin,
            configurations,
        )?;
        clock.advance(DurationNanos::from_nanos(3_000_000_000))?;
        let first = parents(&affected, &first_configuration, 1)?;
        let other = parents(&healthy, &other_configuration, 1)?;
        publisher.update_station(&affected, &first, &clock)?;
        publisher.update_station(&healthy, &other, &clock)?;
        regional.update_station(&affected, &first, &clock)?;
        regional.update_station(&healthy, &other, &clock)?;
        assert!(regional.regional_work.is_some());
        assert_eq!(regional.summary.onsets.p_assessments, 2);
        assert_eq!(publisher.summary.onsets.p_assessments, 2);
        assert_eq!(publisher.summary.onsets.missing_candidate, 0);
        assert_eq!(publisher.summary.source.metadata_unavailable, 2);
        assert!(regional.availability_refusals().is_none());

        // A retained waveform can be old in UTC even when the original pick
        // was just produced on a healthy regional monotonic clock.
        let window = i64::try_from(regional.summary.config.source.observation_window_nanos)?;
        let host_now = UtcTimestamp::from_unix_nanos(origin.unix_nanos() + 2 * window)?;
        let retained_at_host_clock = ManualClock::new(
            ServerReceiptTimestamp::new(host_now),
            clock.now()?.monotonic,
        );
        let retained = parents(&healthy, &other_configuration, 4)?;
        assert!(
            regional
                .update_station(&healthy, &retained, &retained_at_host_clock)?
                .is_empty()
        );
        let reasons = regional
            .availability_refusals()
            .ok_or("onset age refusal")?;
        assert_eq!(reasons.onset_age_at_least_window, 1);
        assert_eq!(reasons.processing_window_elapsed, 0);
        assert_eq!(reasons.before_station_reset, 0);
        assert_eq!(regional.summary.source.availability_outside_session, 1);
        assert_eq!(regional.summary.onsets.p_assessments, 2);

        let foreign = parents(&affected, &other_configuration, 2)?;
        foreign[1].validate()?;
        assert!(
            publisher
                .update_station(&affected, &foreign[1..], &clock)
                .expect_err("valid original pick with another station's configuration")
                .to_string()
                .contains("different station detector configuration")
        );
        let incorrect_response = parents(
            &affected,
            &StationDetectorConfiguration {
                configuration_sha256: first_hash,
                response_profile: ResponseCorrectionProfile::NyquistRegularizedV6,
            },
            2,
        )?;
        assert!(
            publisher
                .update_station(&affected, &incorrect_response[..1], &clock)
                .expect_err("candidate response must match the declared station profile")
                .to_string()
                .contains("station provenance")
        );
        let mut mismatched = first[1].clone();
        mismatched.producer.configuration_sha256 = other_hash;
        // The first pick already has a witness. A separate identity exercises
        // the candidate-to-station binding after the configuration check.
        let mut pick: PhasePick = serde_json::from_value(mismatched.payload)?;
        pick.pick_id.push_str(".cross-station");
        mismatched = eew_station::envelope::pick_envelope(
            &mismatched.producer,
            mismatched.created_utc,
            Revision::FIRST,
            &pick,
        )?;
        assert!(
            publisher
                .update_station(&healthy, &[mismatched], &clock)
                .expect_err("a pick cannot borrow another station's candidate")
                .to_string()
                .contains("original authority")
        );

        clock.advance(DurationNanos::from_nanos(1_000_000_000))?;
        assert!(
            publisher
                .reset_stations(std::slice::from_ref(&affected), &clock)?
                .is_empty()
        );
        let late = parents(&affected, &first_configuration, 3)?;
        assert!(
            publisher
                .update_station(&affected, &late, &clock)?
                .is_empty()
        );
        assert_eq!(publisher.summary.source.availability_outside_session, 2);
        let reasons = publisher
            .availability_refusals()
            .ok_or("pre-reset refusals")?;
        assert_eq!(reasons.before_station_reset, 2);
        assert_eq!(reasons.onset_age_at_least_window, 0);
        assert!(publisher.candidates.contains_key("authority.OTHER.1"));
        assert!(publisher.picks.contains_key(other[1].product_id.as_str()));
        assert!(!publisher.picks.contains_key(late[1].product_id.as_str()));
        assert!(!publisher.candidates.contains_key("authority.FIRST.3"));
        Ok(())
    }

    #[test]
    fn regional_pick_window_survives_the_lifetime_cap_and_withholds_stale_repeats()
    -> Result<(), Box<dyn Error>> {
        use eew_core::ManualClock;
        use eew_domain::{DurationNanos, ServerReceiptTimestamp};
        use eew_products::timing::{
            PickProcessingTiming, StationMonotonicBoundaries, StationProcessingTiming,
            StationUtcBoundaries,
        };

        let producer = crate::test_support::producer();
        let config = fixture_config()?;
        let bytes = serde_json::to_vec(&config)?;
        let origin = UtcTimestamp::from_unix_nanos(1_800_000_000_000_000_000)?;
        let clock = ManualClock::new(
            ServerReceiptTimestamp::new(origin),
            MonotonicTimestamp::from_nanos(0),
        );
        let mut regional = Publisher::new_regional(&producer, &bytes, "regional.test", origin)?;
        let mut legacy = Publisher::new(&producer, &bytes, "regional.test", origin)?;
        assert_ne!(
            regional.summary.configuration_sha256,
            legacy.summary.configuration_sha256
        );
        assert_eq!(
            regional.summary.original_config_sha256,
            legacy.summary.original_config_sha256
        );
        let scenario = crate::scenario::BundledScenario::build(
            &producer,
            ProtocolTimestamp::from_utc(origin),
        )?;
        let mut template = scenario
            .due_through(u64::MAX)
            .into_iter()
            .find(|item| item.envelope.product_kind == ProductKind::PhasePick)
            .ok_or("authored timed pick")?
            .envelope
            .clone();
        let mut payload: PhasePick = serde_json::from_value(template.payload.clone())?;

        let mut first = None;
        for ordinal in 0..=MAX_PICKS {
            let now = clock.now()?;
            let at = now.utc.utc();
            let position = now.monotonic;
            payload.pick_id = format!("authored.window.{ordinal}");
            payload.state = PickState::Preliminary;
            payload.onset_utc = at;
            payload.refinement_wait_nanos = Some(0);
            payload.timing = Some(PickProcessingTiming::new(
                StationProcessingTiming::from_boundaries(
                    StationUtcBoundaries {
                        preprocessing_started_at: at,
                        preprocessing_completed_at: at,
                        product_created_at: at,
                    },
                    StationMonotonicBoundaries {
                        first_observed_at: position,
                        preprocessing_started_at: position,
                        preprocessing_completed_at: position,
                        adapter_started_at: position,
                        product_created_at: position,
                    },
                )?,
                DurationNanos::from_nanos(0),
            ));
            template.product_id =
                OpaqueId::new("pick", eew_station::envelope::pick_product_id(&payload))?;
            template.created_utc = ProtocolTimestamp::from_utc(at);
            template.effective_utc = template.created_utc;
            template.expiry_utc = None;
            template.payload = serde_json::to_value(&payload)?;
            template.validate()?;
            let input = std::slice::from_ref(&template);
            assert!(regional.update(input, &clock)?.is_empty());
            assert_eq!(regional.picks.len(), 1);
            if ordinal < MAX_PICKS {
                assert!(legacy.update(input, &clock)?.is_empty());
            } else {
                assert!(matches!(
                    legacy.update(input, &clock),
                    Err(crate::BackendError::DevelopmentSourceCapacity { .. })
                ));
            }
            if ordinal == 0 {
                first = Some(template.clone());
                assert!(regional.update(input, &clock)?.is_empty());
                assert_eq!(regional.summary.source.duplicate_references, 1);
                let mut rewrite = template.clone();
                rewrite.payload["confidence"]["score"] = serde_json::json!(0.5);
                assert!(
                    regional
                        .update(&[rewrite], &clock)
                        .expect_err("conflicting duplicate within the original lease")
                        .to_string()
                        .contains("live source original pick rewrite")
                );
            }
            clock.advance(DurationNanos::from_nanos(
                config.source.observation_window_nanos,
            ))?;
        }
        assert!(
            regional
                .update(&[first.ok_or("first pick")?], &clock)?
                .is_empty()
        );
        assert!(regional.picks.is_empty());
        assert_eq!(regional.summary.source.availability_outside_session, 1);
        let reasons = regional
            .availability_refusals()
            .ok_or("elapsed processing window")?;
        assert_eq!(reasons.processing_window_elapsed, 1);
        assert_eq!(reasons.onset_age_at_least_window, 0);
        assert_eq!(regional.summary.source.admitted_observations, 0);
        Ok(())
    }

    #[test]
    fn regional_witness_overflow_preserves_conflicts_and_reopens_at_a_fixed_cut()
    -> Result<(), Box<dyn Error>> {
        use eew_domain::{DurationNanos, ServerReceiptTimestamp};
        use eew_products::timing::{
            PickProcessingTiming, StationMonotonicBoundaries, StationProcessingTiming,
            StationUtcBoundaries,
        };

        let config = fixture_config()?;
        let window = config.source.observation_window_nanos;
        let start = UtcTimestamp::from_unix_nanos(1_800_000_000_000_000_000)?;
        let producer = crate::test_support::producer();
        let scenario =
            crate::scenario::BundledScenario::build(&producer, ProtocolTimestamp::from_utc(start))?;
        let templates = scenario.due_through(u64::MAX);
        let parent_template = |kind| {
            templates
                .iter()
                .find(|p| p.envelope.product_kind == kind)
                .ok_or("missing authored witness template")
        };
        let candidate: DetectionCandidate = serde_json::from_value(
            parent_template(ProductKind::DetectionObservation)?
                .envelope
                .payload
                .clone(),
        )?;
        let pick: PhasePick = serde_json::from_value(
            parent_template(ProductKind::PhasePick)?
                .envelope
                .payload
                .clone(),
        )?;
        let parent =
            |kind, name: &str, reading: ClockReading| -> Result<ProductEnvelope, Box<dyn Error>> {
                let at = reading.utc.utc();
                let mono = reading.monotonic;
                let timing = StationProcessingTiming::from_boundaries(
                    StationUtcBoundaries {
                        preprocessing_started_at: at,
                        preprocessing_completed_at: at,
                        product_created_at: at,
                    },
                    StationMonotonicBoundaries {
                        first_observed_at: mono,
                        preprocessing_started_at: mono,
                        preprocessing_completed_at: mono,
                        adapter_started_at: mono,
                        product_created_at: mono,
                    },
                )?;
                let created = ProtocolTimestamp::from_utc(at);
                if kind == ProductKind::DetectionObservation {
                    let mut candidate = candidate.clone();
                    candidate.candidate_id = name.to_owned();
                    candidate.created_at_utc = at;
                    candidate.created_at_monotonic = mono;
                    candidate.first_sample_utc = at;
                    candidate.first_crossing_utc = at;
                    candidate.latest_sample_utc = at;
                    candidate.timing = Some(timing);
                    candidate.latency = eew_products::detection::CandidateLatency {
                        observation_wait_nanos: Some(0),
                        preprocessing_nanos: Some(0),
                        queue_nanos: Some(0),
                        compute_nanos: Some(0),
                    };
                    candidate.lineage.pipeline_identity =
                        ResponseCorrectionProfile::CompensatedAnchorV5
                            .identity()
                            .to_owned();
                    candidate.lineage.response_corrected = true;
                    Ok(eew_station::envelope::candidate_envelope(
                        &producer,
                        created,
                        Revision::FIRST,
                        &candidate,
                    )?)
                } else {
                    let mut pick = pick.clone();
                    pick.pick_id = name.to_owned();
                    pick.state = PickState::Preliminary;
                    pick.onset_utc = at;
                    pick.refinement_wait_nanos = Some(0);
                    pick.timing = Some(PickProcessingTiming::new(
                        timing,
                        DurationNanos::from_nanos(0),
                    ));
                    Ok(eew_station::envelope::pick_envelope(
                        &producer,
                        created,
                        Revision::FIRST,
                        &pick,
                    )?)
                }
            };
        for (kind, cause, limit, rewrite_error) in [
            (
                ProductKind::DetectionObservation,
                FitWorkLimit::CandidateWitnesses,
                MAX_CANDIDATES,
                "live candidate rewrite",
            ),
            (
                ProductKind::PhasePick,
                FitWorkLimit::PickWitnesses,
                MAX_PICKS,
                "live source original pick rewrite",
            ),
        ] {
            let clock = ManualClock::new(
                ServerReceiptTimestamp::new(start),
                MonotonicTimestamp::from_nanos(0),
            );
            let advance = |to| -> Result<ClockReading, Box<dyn Error>> {
                let now = clock.now()?.monotonic.nanos();
                clock.advance(DurationNanos::from_nanos(to - now))?;
                Ok(clock.now()?)
            };
            let mut publisher = Publisher::new_regional(
                &producer,
                &serde_json::to_vec(&config)?,
                "regional.witness-recovery",
                start,
            )?;
            let stale = parent(kind, "loaded.stale", clock.now()?)?;
            let ready_at = 40_000_000_000;
            let ready = advance(ready_at)?;
            add_fixture_p_support(&mut publisher, 1, ready.utc.utc(), ready_at + window)?;
            publisher.state.actual_clock = Some(ready);
            let FitAttempt::Complete(initial) =
                publisher.fit_observations(ready.monotonic, Instant::now() + COMPUTE_BUDGET)?
            else {
                return Err("initial fit deferred".into());
            };
            publisher.state.revise(initial.hypotheses, ready_at)?;
            let heads = publisher.update(&[], &clock)?;
            assert_eq!(heads.len(), 4);

            let first = parent(kind, "loaded.first", ready)?;
            assert!(
                publisher
                    .update(std::slice::from_ref(&first), &clock)?
                    .is_empty()
            );
            for index in 1..limit {
                let reading = advance(ready_at + u64::try_from(index)? * 1_000_000)?;
                let product = parent(kind, &format!("loaded.{index}"), reading)?;
                assert!(publisher.update(&[product], &clock)?.is_empty());
            }
            let failure_at = 41_000_000_000;
            let reading = advance(failure_at)?;
            assert!(publisher.update(&[stale], &clock)?.is_empty());
            assert_eq!(publisher.fit_retry(), None);
            assert_eq!(publisher.published_heads.len(), heads.len());

            let excess = parent(kind, "loaded.excess", reading)?;
            let cancelled = publisher.update(&[excess], &clock)?;
            assert_eq!(cancelled.len(), heads.len());
            assert!(heads.iter().all(|head| cancelled.iter().any(|closed| {
                head.product_id == closed.product_id
                    && head.revision.next() == Some(closed.revision)
                    && closed.lifecycle == Lifecycle::Cancelled
            })));
            let cutoff = failure_at + window;
            let retry = FitRetry {
                limit: cause,
                retry_at_monotonic: MonotonicTimestamp::from_nanos(cutoff),
            };
            assert_eq!(
                publisher.take_fit_work_transition(),
                Some(FitWorkTransition::Deferred(retry))
            );
            assert!(
                publisher
                    .update(std::slice::from_ref(&first), &clock)?
                    .is_empty()
            );
            let mut rewrite = first;
            if kind == ProductKind::DetectionObservation {
                rewrite.payload["lineage"]["source_reference"] =
                    serde_json::json!("loaded.changed");
            } else {
                rewrite.payload["confidence"]["score"] = serde_json::json!(0.5);
            }
            assert!(
                publisher
                    .update(&[rewrite], &clock)
                    .expect_err("known identity rewrite")
                    .to_string()
                    .contains(rewrite_error)
            );
            assert_eq!(publisher.candidates.len() + publisher.picks.len(), limit);

            // By this point the stored witnesses have expired. Both input kinds
            // still wait for the fixed cut, even if more arrivals are queued.
            let nearly = advance(cutoff - 1)?;
            let held = [
                parent(ProductKind::DetectionObservation, "held.candidate", nearly)?,
                parent(ProductKind::PhasePick, "held.pick", nearly)?,
            ];
            assert!(publisher.update(&held, &clock)?.is_empty());
            assert_eq!(publisher.candidates.len() + publisher.picks.len(), 0);
            assert_eq!(publisher.fit_retry(), Some(retry));
            assert_eq!(publisher.take_fit_work_transition(), None);
            assert_eq!(publisher.summary.source.witness_capacity_refusals, Some(3));
            if cause == FitWorkLimit::PickWitnesses {
                publisher.invalidate();
            }
            let reopened = advance(cutoff)?;
            let fresh = [
                parent(ProductKind::DetectionObservation, "new.candidate", reopened)?,
                parent(ProductKind::PhasePick, "new.pick", reopened)?,
            ];
            let batch = [held.as_slice(), fresh.as_slice()].concat();
            assert!(publisher.update(&batch, &clock)?.is_empty());
            assert_eq!(publisher.candidates.len(), 1);
            assert_eq!(publisher.picks.len(), 1);
            assert!(publisher.candidates.contains_key("new.candidate"));
            assert!(publisher.picks.contains_key(fresh[1].product_id.as_str()));
            assert_eq!(
                publisher.take_fit_work_transition(),
                Some(FitWorkTransition::Resumed)
            );
            assert_eq!(publisher.fit_retry(), None);
            assert!(publisher.summary.onsets.scientific_path_available);
            let refused = publisher
                .availability_refusals()
                .ok_or("missing pre-recovery refusals")?;
            assert_eq!(refused.before_source_recovery, Some(2));
        }
        Ok(())
    }

    #[test]
    fn regional_source_reclaims_closed_events_without_reusing_identity_or_losing_live_heads()
    -> Result<(), Box<dyn Error>> {
        use eew_core::{EventBirth, EventLifecycleState};
        use eew_domain::{DurationNanos, ServerReceiptTimestamp};

        let producer = crate::test_support::producer();
        let bytes = serde_json::to_vec(&fixture_config()?)?;
        let origin = UtcTimestamp::from_unix_nanos(1_800_000_000_000_000_000)?;
        let clock = ManualClock::new(
            ServerReceiptTimestamp::new(origin),
            MonotonicTimestamp::from_nanos(0),
        );
        let mut regional = Publisher::new_regional(&producer, &bytes, "regional.events", origin)?;
        let mut legacy = Publisher::new(&producer, &bytes, "regional.events", origin)?;
        let birth = || {
            EventLifecycleCommand::Birth(EventBirth {
                evidence_refs: vec![ContentHash::from_bytes([1; 32])],
                lease: DurationNanos::from_nanos(1_000_000_000),
            })
        };
        let kept = regional.state.owner.apply(birth(), &clock)?[0].clone();
        legacy.state.owner.apply(birth(), &clock)?;
        for ordinal in 2..=131 {
            let event = regional.state.owner.apply(birth(), &clock)?[0].clone();
            assert_eq!(event.identity.event_id.sequence, ordinal);
            regional.state.owner.apply(
                EventLifecycleCommand::Transition {
                    expected: event.identity,
                    state: EventLifecycleState::Cancelled,
                },
                &clock,
            )?;
            assert!(regional.update(&[], &clock)?.is_empty());
            assert_eq!(
                regional.state.owner.records().collect::<Vec<_>>(),
                vec![&kept],
            );
            if ordinal <= 128 {
                let terminal = legacy.state.owner.apply(birth(), &clock)?[0].identity;
                legacy.state.owner.apply(
                    EventLifecycleCommand::Transition {
                        expected: terminal,
                        state: EventLifecycleState::Cancelled,
                    },
                    &clock,
                )?;
                assert!(legacy.update(&[], &clock)?.is_empty());
            }
        }
        assert_eq!(legacy.state.owner.records().len(), 128);
        assert!(legacy.state.owner.apply(birth(), &clock).is_err());
        Ok(())
    }
}
