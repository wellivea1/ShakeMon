//! Bounded causal aggregation of explicit station and provider health evidence.
//!
//! This boundary consumes already value-free component-health and optional
//! component-correlation summaries. It never infers shared infrastructure from
//! waveform similarity. Provider/endpoint dependencies come from exact input
//! identity; clock, power, transport, cable, landing, and interrogator
//! dependencies must be declared by a caller-owned registry.

use std::collections::{BTreeMap, BTreeSet};

use eew_domain::{ContentHash, EndpointId, MonotonicTimestamp, ProviderId, UtcTimestamp};
use serde::Serialize;
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::{
    ComponentCoherenceAvailability, ComponentCoherenceWindowSummary, ComponentEligibility,
    ComponentGroupKey, HealthAssessedComponentWindowSummary, HealthUseRecommendation,
    WAVEFORM_HEALTH_ANALYZER_IDENTITY, WaveformHealthAvailability, WaveformHealthLevel,
};

/// Stable identity for this aggregation boundary.
pub const STATION_PROVIDER_HEALTH_AGGREGATION_IDENTITY: &str =
    "eew-core/causal-station-provider-health-aggregation/1";
/// Reference-only freshness window. It is not an SLO or a provider guarantee.
pub const DEFAULT_HEALTH_AGGREGATION_FRESHNESS_NANOS: u64 = 30_000_000_000;
/// Default number of exact station-instrument paths in one registry.
pub const DEFAULT_HEALTH_AGGREGATION_MAX_REGISTERED_PATHS: usize = 1_024;
/// Default number of caller-declared shared dependencies on one path.
pub const DEFAULT_HEALTH_AGGREGATION_MAX_DECLARED_DEPENDENCIES_PER_PATH: usize = 16;
/// Default number of distinct dependency aggregates.
pub const DEFAULT_HEALTH_AGGREGATION_MAX_DEPENDENCY_GROUPS: usize = 8_192;
/// Compiled freshness-window ceiling.
pub const MAX_HEALTH_AGGREGATION_FRESHNESS_NANOS: u64 = 86_400_000_000_000;
/// Compiled registry ceiling.
pub const MAX_HEALTH_AGGREGATION_REGISTERED_PATHS: usize = 100_000;
/// Compiled declared-dependency ceiling per station path.
pub const MAX_HEALTH_AGGREGATION_DECLARED_DEPENDENCIES_PER_PATH: usize = 64;
/// Compiled dependency-aggregate ceiling.
pub const MAX_HEALTH_AGGREGATION_DEPENDENCY_GROUPS: usize = 1_000_000;
/// Exact printable identifier bound, matching project identity fields.
pub const MAX_SHARED_INFRASTRUCTURE_IDENTIFIER_BYTES: usize = 255;

/// Caller-owned causal and resource bounds.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct StationProviderHealthAggregationConfig {
    freshness_window_nanos: u64,
    maximum_registered_paths: usize,
    maximum_declared_dependencies_per_path: usize,
    maximum_dependency_groups: usize,
}

impl StationProviderHealthAggregationConfig {
    pub fn new(
        freshness_window_nanos: u64,
        maximum_registered_paths: usize,
        maximum_declared_dependencies_per_path: usize,
        maximum_dependency_groups: usize,
    ) -> Result<Self, StationProviderHealthAggregationError> {
        if !(1_000_000..=MAX_HEALTH_AGGREGATION_FRESHNESS_NANOS).contains(&freshness_window_nanos) {
            return Err(StationProviderHealthAggregationError::InvalidConfig {
                reason: "freshness window must be between 1 ms and 24 h",
            });
        }
        if !(1..=MAX_HEALTH_AGGREGATION_REGISTERED_PATHS).contains(&maximum_registered_paths) {
            return Err(StationProviderHealthAggregationError::InvalidConfig {
                reason: "registered-path capacity must be between 1 and 100,000",
            });
        }
        if maximum_declared_dependencies_per_path
            > MAX_HEALTH_AGGREGATION_DECLARED_DEPENDENCIES_PER_PATH
        {
            return Err(StationProviderHealthAggregationError::InvalidConfig {
                reason: "declared dependencies per path cannot exceed 64",
            });
        }
        if !(1..=MAX_HEALTH_AGGREGATION_DEPENDENCY_GROUPS).contains(&maximum_dependency_groups) {
            return Err(StationProviderHealthAggregationError::InvalidConfig {
                reason: "dependency-group capacity must be between 1 and 1,000,000",
            });
        }
        Ok(Self {
            freshness_window_nanos,
            maximum_registered_paths,
            maximum_declared_dependencies_per_path,
            maximum_dependency_groups,
        })
    }

    #[must_use]
    pub const fn bounded() -> Self {
        Self {
            freshness_window_nanos: DEFAULT_HEALTH_AGGREGATION_FRESHNESS_NANOS,
            maximum_registered_paths: DEFAULT_HEALTH_AGGREGATION_MAX_REGISTERED_PATHS,
            maximum_declared_dependencies_per_path:
                DEFAULT_HEALTH_AGGREGATION_MAX_DECLARED_DEPENDENCIES_PER_PATH,
            maximum_dependency_groups: DEFAULT_HEALTH_AGGREGATION_MAX_DEPENDENCY_GROUPS,
        }
    }

    #[must_use]
    pub const fn freshness_window_nanos(self) -> u64 {
        self.freshness_window_nanos
    }

    #[must_use]
    pub const fn maximum_registered_paths(self) -> usize {
        self.maximum_registered_paths
    }

    #[must_use]
    pub const fn maximum_declared_dependencies_per_path(self) -> usize {
        self.maximum_declared_dependencies_per_path
    }

    #[must_use]
    pub const fn maximum_dependency_groups(self) -> usize {
        self.maximum_dependency_groups
    }
}

impl Default for StationProviderHealthAggregationConfig {
    fn default() -> Self {
        Self::bounded()
    }
}

/// Explicit shared-infrastructure class. No class is inferred from samples.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SharedInfrastructureDependencyKind {
    TransportPath,
    Clock,
    Power,
    Cable,
    Landing,
    Interrogator,
}

/// One caller-declared shared dependency with an exact validated identity.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub struct SharedInfrastructureDependency {
    kind: SharedInfrastructureDependencyKind,
    identifier: String,
}

impl SharedInfrastructureDependency {
    pub fn new(
        kind: SharedInfrastructureDependencyKind,
        identifier: impl Into<String>,
    ) -> Result<Self, StationProviderHealthAggregationError> {
        let identifier = identifier.into();
        validate_dependency_identifier(&identifier)?;
        Ok(Self { kind, identifier })
    }

    #[must_use]
    pub const fn kind(&self) -> SharedInfrastructureDependencyKind {
        self.kind
    }

    #[must_use]
    pub fn identifier(&self) -> &str {
        &self.identifier
    }
}

/// Stable station-instrument observation path. The metadata snapshot itself may
/// advance while this provider/path identity remains registered.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub struct StationInstrumentPathIdentity {
    waveform_provider: ProviderId,
    waveform_endpoint: EndpointId,
    network: String,
    station: String,
    location: String,
    channel_family: String,
    metadata_provider: ProviderId,
    metadata_endpoint: EndpointId,
}

impl StationInstrumentPathIdentity {
    #[must_use]
    pub fn from_group(group: &ComponentGroupKey) -> Self {
        Self {
            waveform_provider: group.waveform_provider().clone(),
            waveform_endpoint: group.waveform_endpoint().clone(),
            network: group.network().to_owned(),
            station: group.station().to_owned(),
            location: group.location().to_owned(),
            channel_family: group.channel_family().to_owned(),
            metadata_provider: group.metadata_provider().clone(),
            metadata_endpoint: group.metadata_endpoint().clone(),
        }
    }

    #[must_use]
    pub fn network(&self) -> &str {
        &self.network
    }

    #[must_use]
    pub fn station(&self) -> &str {
        &self.station
    }

    #[must_use]
    pub fn location(&self) -> &str {
        &self.location
    }

    #[must_use]
    pub fn channel_family(&self) -> &str {
        &self.channel_family
    }

    #[must_use]
    pub const fn waveform_provider(&self) -> &ProviderId {
        &self.waveform_provider
    }

    #[must_use]
    pub const fn waveform_endpoint(&self) -> &EndpointId {
        &self.waveform_endpoint
    }

    #[must_use]
    pub const fn metadata_provider(&self) -> &ProviderId {
        &self.metadata_provider
    }

    #[must_use]
    pub const fn metadata_endpoint(&self) -> &EndpointId {
        &self.metadata_endpoint
    }
}

/// Physical station hierarchy used only for aggregation, never as a stream key.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub struct PhysicalStationIdentity {
    pub network: String,
    pub station: String,
}

impl From<&StationInstrumentPathIdentity> for PhysicalStationIdentity {
    fn from(path: &StationInstrumentPathIdentity) -> Self {
        Self {
            network: path.network.clone(),
            station: path.station.clone(),
        }
    }
}

/// A derived or explicitly declared dependency grouping.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HealthDependencyIdentity {
    FdsnNetwork {
        network: String,
    },
    WaveformProvider {
        provider: ProviderId,
    },
    WaveformEndpoint {
        provider: ProviderId,
        endpoint: EndpointId,
    },
    MetadataProvider {
        provider: ProviderId,
    },
    MetadataEndpoint {
        provider: ProviderId,
        endpoint: EndpointId,
    },
    SharedInfrastructure {
        dependency: SharedInfrastructureDependency,
    },
}

/// One caller-owned expected station-instrument path.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct StationHealthRegistration {
    pub path: StationInstrumentPathIdentity,
    pub declared_shared_dependencies: Vec<SharedInfrastructureDependency>,
}

impl StationHealthRegistration {
    pub fn from_group(
        group: &ComponentGroupKey,
        mut declared_shared_dependencies: Vec<SharedInfrastructureDependency>,
    ) -> Result<Self, StationProviderHealthAggregationError> {
        declared_shared_dependencies.sort();
        for pair in declared_shared_dependencies.windows(2) {
            if pair[0] == pair[1] {
                return Err(
                    StationProviderHealthAggregationError::DuplicateDeclaredDependency {
                        dependency: pair[0].clone(),
                    },
                );
            }
        }
        Ok(Self {
            path: StationInstrumentPathIdentity::from_group(group),
            declared_shared_dependencies,
        })
    }

    #[must_use]
    pub const fn path(&self) -> &StationInstrumentPathIdentity {
        &self.path
    }

    #[must_use]
    pub fn declared_shared_dependencies(&self) -> &[SharedInfrastructureDependency] {
        &self.declared_shared_dependencies
    }

    fn dependency_identities(&self) -> Vec<HealthDependencyIdentity> {
        let mut dependencies = vec![
            HealthDependencyIdentity::FdsnNetwork {
                network: self.path.network.clone(),
            },
            HealthDependencyIdentity::WaveformProvider {
                provider: self.path.waveform_provider.clone(),
            },
            HealthDependencyIdentity::WaveformEndpoint {
                provider: self.path.waveform_provider.clone(),
                endpoint: self.path.waveform_endpoint.clone(),
            },
            HealthDependencyIdentity::MetadataProvider {
                provider: self.path.metadata_provider.clone(),
            },
            HealthDependencyIdentity::MetadataEndpoint {
                provider: self.path.metadata_provider.clone(),
                endpoint: self.path.metadata_endpoint.clone(),
            },
        ];
        dependencies.extend(
            self.declared_shared_dependencies
                .iter()
                .cloned()
                .map(|dependency| HealthDependencyIdentity::SharedInfrastructure { dependency }),
        );
        dependencies.sort();
        dependencies
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ComponentCorrelationAggregationState {
    NotSupplied,
    Available,
    Unavailable,
}

/// Value-free retained observation for one registered path.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct StationPathHealthObservationSummary {
    pub exact_component_group: ComponentGroupKey,
    pub record_start_utc: UtcTimestamp,
    pub record_end_exclusive_utc: UtcTimestamp,
    pub observed_at_monotonic: MonotonicTimestamp,
    pub component_eligibility: ComponentEligibility,
    pub station_health_level: WaveformHealthLevel,
    pub existing_detection_recommendation: HealthUseRecommendation,
    pub existing_amplitude_recommendation: HealthUseRecommendation,
    pub component_correlation_state: ComponentCorrelationAggregationState,
    pub health_summary_sha256: ContentHash,
    pub coherence_summary_sha256: Option<ContentHash>,
    pub coherence_observation_sha256: Option<ContentHash>,
    pub observation_sha256: ContentHash,
}

/// Current registry exposure state at one monotonic snapshot time.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum RegisteredStationPathExposure {
    NeverObserved,
    Current {
        age_nanos: u64,
        observation: StationPathHealthObservationSummary,
    },
    Stale {
        age_nanos: u64,
        maximum_current_age_nanos: u64,
        observation: StationPathHealthObservationSummary,
    },
}

/// One bounded value-free registry row in an aggregation snapshot.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct RegisteredStationPathHealthSummary {
    pub registration: StationHealthRegistration,
    pub dependency_identities: Vec<HealthDependencyIdentity>,
    pub exposure: RegisteredStationPathExposure,
}

/// Exact exposure and existing-health counts. No count is a probability.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
pub struct HealthExposureCounts {
    pub expected_paths: usize,
    pub current_paths: usize,
    pub stale_paths: usize,
    pub never_observed_paths: usize,
    pub excluded_current_paths: usize,
    pub healthy_current_paths: usize,
    pub unknown_current_paths: usize,
    pub degraded_current_paths: usize,
    pub ineligible_current_paths: usize,
    pub correlation_not_supplied_current_paths: usize,
    pub correlation_available_current_paths: usize,
    pub correlation_unavailable_current_paths: usize,
}

/// Aggregation for one physical FDSN network/station identity.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct PhysicalStationHealthAggregateSummary {
    pub station: PhysicalStationIdentity,
    pub waveform_observation_paths: usize,
    pub counts: HealthExposureCounts,
    pub complete_current_exposure: bool,
    pub automatic_weight_change: bool,
    pub numeric_station_weight_emitted: bool,
}

/// The result never assigns a cause to coincident existing degradation.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CommonModeCauseAttribution {
    NotInferredObservationOnly,
}

/// Infrastructure independence remains the open OQ12 review problem.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InfrastructureIndependenceAssessment {
    UnavailableRequiresReviewedDependencyModel,
}

/// Aggregation for one exact dependency identity.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct DependencyHealthAggregateSummary {
    pub dependency: HealthDependencyIdentity,
    pub counts: HealthExposureCounts,
    pub expected_unique_stations: usize,
    pub current_unique_stations: usize,
    pub degraded_or_ineligible_current_unique_stations: usize,
    pub multiple_station_degradation_observed: bool,
    pub complete_current_exposure: bool,
    pub cause_attribution: CommonModeCauseAttribution,
    pub independence: InfrastructureIndependenceAssessment,
    pub automatic_weight_change: bool,
    pub numeric_station_weight_emitted: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "trigger", rename_all = "snake_case")]
pub enum StationProviderHealthAggregationTrigger {
    InputObservation {
        path: Box<StationInstrumentPathIdentity>,
        observation_sha256: ContentHash,
    },
    ClockAdvance,
}

/// One deterministic, bounded, value-free aggregation snapshot.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct StationProviderHealthAggregationSnapshot {
    pub schema_version: &'static str,
    pub aggregation_identity: &'static str,
    pub config: StationProviderHealthAggregationConfig,
    pub registry_sha256: ContentHash,
    pub trigger: StationProviderHealthAggregationTrigger,
    pub snapshot_monotonic: MonotonicTimestamp,
    pub state_reset: bool,
    pub registered_paths: Vec<RegisteredStationPathHealthSummary>,
    pub stations: Vec<PhysicalStationHealthAggregateSummary>,
    pub dependencies: Vec<DependencyHealthAggregateSummary>,
    pub overall_counts: HealthExposureCounts,
    pub multiple_station_degradation_dependency_groups: usize,
    pub input_lineage_sha256: ContentHash,
    pub snapshot_sha256: ContentHash,
    pub caller_declared_registry: bool,
    pub explicit_tick_required_for_staleness: bool,
    pub waveform_correlation_used_to_infer_dependencies: bool,
    pub cause_attribution: CommonModeCauseAttribution,
    pub independence: InfrastructureIndependenceAssessment,
    pub existing_categorical_recommendations_preserved: bool,
    pub automatic_weight_change: bool,
    pub numeric_station_weight_emitted: bool,
    pub sample_values_displayed: bool,
    pub experimental: bool,
    pub warning_capability: bool,
    pub qualification: &'static str,
}

/// Cumulative work plus the last snapshot's current exposure.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct StationProviderHealthAggregationStatistics {
    pub schema_version: &'static str,
    pub input_observations: u64,
    pub clock_advances: u64,
    pub snapshots: u64,
    pub explicit_resets: u64,
    pub state_resets_reported: u64,
    pub overload_rejections: u64,
    pub registered_paths: usize,
    pub registered_stations: usize,
    pub dependency_groups: usize,
    pub tracked_latest_observations: usize,
    pub last_snapshot_counts: HealthExposureCounts,
    pub last_multiple_station_degradation_dependency_groups: usize,
    pub last_snapshot_monotonic: Option<MonotonicTimestamp>,
}

#[derive(Clone, Debug, Default)]
struct Counters {
    input_observations: u64,
    clock_advances: u64,
    snapshots: u64,
    explicit_resets: u64,
    state_resets_reported: u64,
    overload_rejections: u64,
}

#[derive(Clone, Debug)]
struct RegistrationState {
    registration: StationHealthRegistration,
    dependencies: Vec<HealthDependencyIdentity>,
}

#[derive(Clone, Debug)]
struct RetainedObservation {
    summary: StationPathHealthObservationSummary,
}

#[derive(Clone, Debug, Default)]
struct AggregateAccumulator {
    counts: HealthExposureCounts,
    expected_stations: BTreeSet<PhysicalStationIdentity>,
    current_stations: BTreeSet<PhysicalStationIdentity>,
    affected_stations: BTreeSet<PhysicalStationIdentity>,
}

/// Invalid registry, mismatched lineage, clock, bound, or arithmetic failure.
#[derive(Clone, Debug, Error, PartialEq)]
pub enum StationProviderHealthAggregationError {
    #[error("invalid station/provider health aggregation configuration: {reason}")]
    InvalidConfig { reason: &'static str },
    #[error("shared infrastructure dependency identifier is invalid: {reason}")]
    InvalidDependencyIdentifier { reason: &'static str },
    #[error("duplicate declared shared dependency {dependency:?}")]
    DuplicateDeclaredDependency {
        dependency: SharedInfrastructureDependency,
    },
    #[error("station/provider health registry cannot be empty")]
    EmptyRegistry,
    #[error("registered station path capacity {capacity} exceeded by {actual} paths")]
    RegisteredPathCapacityExceeded { actual: usize, capacity: usize },
    #[error("station path {path:?} declares {actual} dependencies; maximum is {maximum}")]
    DeclaredDependencyCapacityExceeded {
        path: Box<StationInstrumentPathIdentity>,
        actual: usize,
        maximum: usize,
    },
    #[error("duplicate station-instrument registration {path:?}")]
    DuplicateRegistration {
        path: Box<StationInstrumentPathIdentity>,
    },
    #[error("dependency-group capacity {capacity} exceeded by {actual} groups")]
    DependencyGroupCapacityExceeded { actual: usize, capacity: usize },
    #[error("station/provider health registry could not be serialized")]
    RegistrySerialization,
    #[error("station/provider health input could not be serialized")]
    InputSerialization,
    #[error("station/provider health snapshot could not be serialized")]
    SnapshotSerialization,
    #[error("unregistered station-instrument path {path:?}")]
    UnregisteredPath {
        path: Box<StationInstrumentPathIdentity>,
    },
    #[error("waveform-health summary is internally inconsistent")]
    HealthSummaryMismatch,
    #[error("component-correlation and waveform-health summaries do not share exact lineage")]
    CoherenceSummaryMismatch,
    #[error("aggregation monotonic clock moved backwards from {previous_nanos} to {current_nanos}")]
    ProcessingClockMovedBackwards {
        previous_nanos: u64,
        current_nanos: u64,
    },
    #[error("observation event time regressed from {previous:?} to {current:?} for {path:?}")]
    ObservationTimeMovedBackwards {
        path: Box<StationInstrumentPathIdentity>,
        previous: UtcTimestamp,
        current: UtcTimestamp,
    },
    #[error("station/provider health snapshot allocation failed for {requested} items")]
    StateAllocationFailed { requested: usize },
    #[error("station/provider health count arithmetic overflow")]
    CountOverflow,
    #[error("station/provider health statistics counter overflow")]
    CounterOverflow,
}

/// Registry-bound causal analyzer. One latest observation is retained per path.
#[derive(Clone, Debug)]
pub struct StationProviderHealthAggregationAnalyzer {
    config: StationProviderHealthAggregationConfig,
    registrations: BTreeMap<StationInstrumentPathIdentity, RegistrationState>,
    registry_sha256: ContentHash,
    registered_station_count: usize,
    dependency_group_count: usize,
    observations: BTreeMap<StationInstrumentPathIdentity, RetainedObservation>,
    last_clock: Option<MonotonicTimestamp>,
    pending_reset_report: bool,
    counters: Counters,
    last_snapshot_counts: HealthExposureCounts,
    last_multiple_station_degradation_dependency_groups: usize,
}

impl StationProviderHealthAggregationAnalyzer {
    pub fn new(
        config: StationProviderHealthAggregationConfig,
        registrations: Vec<StationHealthRegistration>,
    ) -> Result<Self, StationProviderHealthAggregationError> {
        if registrations.is_empty() {
            return Err(StationProviderHealthAggregationError::EmptyRegistry);
        }
        if registrations.len() > config.maximum_registered_paths() {
            return Err(
                StationProviderHealthAggregationError::RegisteredPathCapacityExceeded {
                    actual: registrations.len(),
                    capacity: config.maximum_registered_paths(),
                },
            );
        }
        let mut states = BTreeMap::new();
        let mut dependency_groups = BTreeSet::new();
        let mut stations = BTreeSet::new();
        for mut registration in registrations {
            if registration.declared_shared_dependencies.len()
                > config.maximum_declared_dependencies_per_path()
            {
                let actual = registration.declared_shared_dependencies.len();
                return Err(
                    StationProviderHealthAggregationError::DeclaredDependencyCapacityExceeded {
                        path: Box::new(registration.path),
                        actual,
                        maximum: config.maximum_declared_dependencies_per_path(),
                    },
                );
            }
            registration.declared_shared_dependencies.sort();
            for pair in registration.declared_shared_dependencies.windows(2) {
                if pair[0] == pair[1] {
                    return Err(
                        StationProviderHealthAggregationError::DuplicateDeclaredDependency {
                            dependency: pair[0].clone(),
                        },
                    );
                }
            }
            let path = registration.path.clone();
            let dependencies = registration.dependency_identities();
            dependency_groups.extend(dependencies.iter().cloned());
            stations.insert(PhysicalStationIdentity::from(&path));
            if states
                .insert(
                    path.clone(),
                    RegistrationState {
                        registration,
                        dependencies,
                    },
                )
                .is_some()
            {
                return Err(
                    StationProviderHealthAggregationError::DuplicateRegistration {
                        path: Box::new(path),
                    },
                );
            }
        }
        if dependency_groups.len() > config.maximum_dependency_groups() {
            return Err(
                StationProviderHealthAggregationError::DependencyGroupCapacityExceeded {
                    actual: dependency_groups.len(),
                    capacity: config.maximum_dependency_groups(),
                },
            );
        }
        let registry_basis = states
            .values()
            .map(|state| (&state.registration, &state.dependencies))
            .collect::<Vec<_>>();
        let registry_sha256 = hash_json(
            b"eew-station-provider-health-registry-v1\0",
            &(config, registry_basis),
            StationProviderHealthAggregationError::RegistrySerialization,
        )?;
        Ok(Self {
            config,
            registrations: states,
            registry_sha256,
            registered_station_count: stations.len(),
            dependency_group_count: dependency_groups.len(),
            observations: BTreeMap::new(),
            last_clock: None,
            pending_reset_report: false,
            counters: Counters::default(),
            last_snapshot_counts: HealthExposureCounts::default(),
            last_multiple_station_degradation_dependency_groups: 0,
        })
    }

    #[must_use]
    pub const fn config(&self) -> StationProviderHealthAggregationConfig {
        self.config
    }

    #[must_use]
    pub const fn registry_sha256(&self) -> ContentHash {
        self.registry_sha256
    }

    pub fn process_observation(
        &mut self,
        observed_at: MonotonicTimestamp,
        health: &HealthAssessedComponentWindowSummary,
        coherence: Option<&ComponentCoherenceWindowSummary>,
    ) -> Result<StationProviderHealthAggregationSnapshot, StationProviderHealthAggregationError>
    {
        self.validate_clock(observed_at)?;
        validate_health_summary(health)?;
        let path = StationInstrumentPathIdentity::from_group(&health.component_window.group);
        if !self.registrations.contains_key(&path) {
            return Err(StationProviderHealthAggregationError::UnregisteredPath {
                path: Box::new(path),
            });
        }
        let (correlation_state, coherence_summary_sha256, coherence_observation_sha256) =
            validate_coherence_summary(health, coherence)?;
        if let Some(previous) = self.observations.get(&path)
            && health.component_window.record_end_exclusive_utc
                < previous.summary.record_end_exclusive_utc
        {
            return Err(
                StationProviderHealthAggregationError::ObservationTimeMovedBackwards {
                    path: Box::new(path),
                    previous: previous.summary.record_end_exclusive_utc,
                    current: health.component_window.record_end_exclusive_utc,
                },
            );
        }
        let health_summary_sha256 = hash_json(
            b"eew-station-provider-health-input-health-v1\0",
            health,
            StationProviderHealthAggregationError::InputSerialization,
        )?;
        let observation_sha256 = hash_json(
            b"eew-station-provider-health-input-observation-v1\0",
            &(&path, observed_at, health, coherence, correlation_state),
            StationProviderHealthAggregationError::InputSerialization,
        )?;
        let summary = StationPathHealthObservationSummary {
            exact_component_group: health.component_window.group.clone(),
            record_start_utc: health.component_window.record_start_utc,
            record_end_exclusive_utc: health.component_window.record_end_exclusive_utc,
            observed_at_monotonic: observed_at,
            component_eligibility: health.component_window.eligibility,
            station_health_level: health.station_health.level,
            existing_detection_recommendation: health.station_health.detection_recommendation,
            existing_amplitude_recommendation: health.station_health.amplitude_recommendation,
            component_correlation_state: correlation_state,
            health_summary_sha256,
            coherence_summary_sha256,
            coherence_observation_sha256,
            observation_sha256,
        };

        let prior = self.observations.get(&path).cloned();
        let prior_clock = self.last_clock;
        let prior_pending_reset = self.pending_reset_report;
        let prior_counters = self.counters.clone();
        let prior_counts = self.last_snapshot_counts;
        let prior_multiple = self.last_multiple_station_degradation_dependency_groups;
        self.observations
            .insert(path.clone(), RetainedObservation { summary });
        self.last_clock = Some(observed_at);
        if let Err(error) = bump(&mut self.counters.input_observations) {
            self.restore_transaction(
                path,
                prior,
                prior_clock,
                prior_pending_reset,
                prior_counters,
                prior_counts,
                prior_multiple,
            );
            return Err(error);
        }
        let trigger = StationProviderHealthAggregationTrigger::InputObservation {
            path: Box::new(path.clone()),
            observation_sha256,
        };
        match self.finish_snapshot(observed_at, trigger) {
            Ok(snapshot) => Ok(snapshot),
            Err(error) => {
                self.restore_transaction(
                    path,
                    prior,
                    prior_clock,
                    prior_pending_reset,
                    prior_counters,
                    prior_counts,
                    prior_multiple,
                );
                self.record_overload_if_applicable(&error)?;
                Err(error)
            }
        }
    }

    pub fn advance_clock(
        &mut self,
        observed_at: MonotonicTimestamp,
    ) -> Result<StationProviderHealthAggregationSnapshot, StationProviderHealthAggregationError>
    {
        self.validate_clock(observed_at)?;
        let prior_clock = self.last_clock;
        let prior_pending_reset = self.pending_reset_report;
        let prior_counters = self.counters.clone();
        let prior_counts = self.last_snapshot_counts;
        let prior_multiple = self.last_multiple_station_degradation_dependency_groups;
        let mut advanced_counters = self.counters.clone();
        bump(&mut advanced_counters.clock_advances)?;
        self.last_clock = Some(observed_at);
        self.counters = advanced_counters;
        match self.finish_snapshot(
            observed_at,
            StationProviderHealthAggregationTrigger::ClockAdvance,
        ) {
            Ok(snapshot) => Ok(snapshot),
            Err(error) => {
                self.last_clock = prior_clock;
                self.pending_reset_report = prior_pending_reset;
                self.counters = prior_counters;
                self.last_snapshot_counts = prior_counts;
                self.last_multiple_station_degradation_dependency_groups = prior_multiple;
                self.record_overload_if_applicable(&error)?;
                Err(error)
            }
        }
    }

    pub fn reset(&mut self) -> Result<(), StationProviderHealthAggregationError> {
        let mut counters = self.counters.clone();
        bump(&mut counters.explicit_resets)?;
        self.observations.clear();
        self.pending_reset_report = true;
        self.counters = counters;
        self.last_snapshot_counts = HealthExposureCounts::default();
        self.last_multiple_station_degradation_dependency_groups = 0;
        Ok(())
    }

    #[must_use]
    pub fn statistics(&self) -> StationProviderHealthAggregationStatistics {
        StationProviderHealthAggregationStatistics {
            schema_version: "eew.station-provider-health-aggregation.statistics/1",
            input_observations: self.counters.input_observations,
            clock_advances: self.counters.clock_advances,
            snapshots: self.counters.snapshots,
            explicit_resets: self.counters.explicit_resets,
            state_resets_reported: self.counters.state_resets_reported,
            overload_rejections: self.counters.overload_rejections,
            registered_paths: self.registrations.len(),
            registered_stations: self.registered_station_count,
            dependency_groups: self.dependency_group_count,
            tracked_latest_observations: self.observations.len(),
            last_snapshot_counts: self.last_snapshot_counts,
            last_multiple_station_degradation_dependency_groups: self
                .last_multiple_station_degradation_dependency_groups,
            last_snapshot_monotonic: self.last_clock,
        }
    }

    fn validate_clock(
        &self,
        current: MonotonicTimestamp,
    ) -> Result<(), StationProviderHealthAggregationError> {
        if let Some(previous) = self.last_clock
            && current < previous
        {
            return Err(
                StationProviderHealthAggregationError::ProcessingClockMovedBackwards {
                    previous_nanos: previous.nanos(),
                    current_nanos: current.nanos(),
                },
            );
        }
        Ok(())
    }

    fn finish_snapshot(
        &mut self,
        observed_at: MonotonicTimestamp,
        trigger: StationProviderHealthAggregationTrigger,
    ) -> Result<StationProviderHealthAggregationSnapshot, StationProviderHealthAggregationError>
    {
        let state_reset = self.pending_reset_report;
        let snapshot = self.build_snapshot(observed_at, trigger, state_reset)?;
        bump(&mut self.counters.snapshots)?;
        if state_reset {
            bump(&mut self.counters.state_resets_reported)?;
        }
        self.pending_reset_report = false;
        self.last_snapshot_counts = snapshot.overall_counts;
        self.last_multiple_station_degradation_dependency_groups =
            snapshot.multiple_station_degradation_dependency_groups;
        Ok(snapshot)
    }

    #[allow(clippy::too_many_arguments)]
    fn restore_transaction(
        &mut self,
        path: StationInstrumentPathIdentity,
        prior: Option<RetainedObservation>,
        prior_clock: Option<MonotonicTimestamp>,
        prior_pending_reset: bool,
        prior_counters: Counters,
        prior_counts: HealthExposureCounts,
        prior_multiple: usize,
    ) {
        if let Some(observation) = prior {
            self.observations.insert(path, observation);
        } else {
            self.observations.remove(&path);
        }
        self.last_clock = prior_clock;
        self.pending_reset_report = prior_pending_reset;
        self.counters = prior_counters;
        self.last_snapshot_counts = prior_counts;
        self.last_multiple_station_degradation_dependency_groups = prior_multiple;
    }

    fn record_overload_if_applicable(
        &mut self,
        error: &StationProviderHealthAggregationError,
    ) -> Result<(), StationProviderHealthAggregationError> {
        if matches!(
            error,
            StationProviderHealthAggregationError::StateAllocationFailed { .. }
        ) {
            bump(&mut self.counters.overload_rejections)?;
        }
        Ok(())
    }

    fn build_snapshot(
        &self,
        observed_at: MonotonicTimestamp,
        trigger: StationProviderHealthAggregationTrigger,
        state_reset: bool,
    ) -> Result<StationProviderHealthAggregationSnapshot, StationProviderHealthAggregationError>
    {
        let mut path_summaries = Vec::new();
        path_summaries
            .try_reserve_exact(self.registrations.len())
            .map_err(
                |_| StationProviderHealthAggregationError::StateAllocationFailed {
                    requested: self.registrations.len(),
                },
            )?;
        let mut station_accumulators: BTreeMap<PhysicalStationIdentity, AggregateAccumulator> =
            BTreeMap::new();
        let mut dependency_accumulators: BTreeMap<HealthDependencyIdentity, AggregateAccumulator> =
            BTreeMap::new();
        let mut overall = HealthExposureCounts::default();

        for (path, registration) in &self.registrations {
            let station = PhysicalStationIdentity::from(path);
            let exposure = match self.observations.get(path) {
                None => RegisteredStationPathExposure::NeverObserved,
                Some(observation) => {
                    let age_nanos = observed_at
                        .nanos()
                        .checked_sub(observation.summary.observed_at_monotonic.nanos())
                        .ok_or(
                            StationProviderHealthAggregationError::ProcessingClockMovedBackwards {
                                previous_nanos: observation.summary.observed_at_monotonic.nanos(),
                                current_nanos: observed_at.nanos(),
                            },
                        )?;
                    if age_nanos <= self.config.freshness_window_nanos() {
                        RegisteredStationPathExposure::Current {
                            age_nanos,
                            observation: observation.summary.clone(),
                        }
                    } else {
                        RegisteredStationPathExposure::Stale {
                            age_nanos,
                            maximum_current_age_nanos: self.config.freshness_window_nanos(),
                            observation: observation.summary.clone(),
                        }
                    }
                }
            };
            update_counts(&mut overall, &exposure)?;
            let station_accumulator = station_accumulators.entry(station.clone()).or_default();
            update_accumulator(station_accumulator, &station, &exposure)?;
            for dependency in &registration.dependencies {
                let dependency_accumulator = dependency_accumulators
                    .entry(dependency.clone())
                    .or_default();
                update_accumulator(dependency_accumulator, &station, &exposure)?;
            }
            path_summaries.push(RegisteredStationPathHealthSummary {
                registration: registration.registration.clone(),
                dependency_identities: registration.dependencies.clone(),
                exposure,
            });
        }

        let mut stations = Vec::new();
        stations
            .try_reserve_exact(station_accumulators.len())
            .map_err(
                |_| StationProviderHealthAggregationError::StateAllocationFailed {
                    requested: station_accumulators.len(),
                },
            )?;
        for (station, accumulator) in station_accumulators {
            stations.push(PhysicalStationHealthAggregateSummary {
                station,
                waveform_observation_paths: accumulator.counts.expected_paths,
                counts: accumulator.counts,
                complete_current_exposure: complete_current_exposure(accumulator.counts),
                automatic_weight_change: false,
                numeric_station_weight_emitted: false,
            });
        }

        let mut dependencies = Vec::new();
        dependencies
            .try_reserve_exact(dependency_accumulators.len())
            .map_err(
                |_| StationProviderHealthAggregationError::StateAllocationFailed {
                    requested: dependency_accumulators.len(),
                },
            )?;
        let mut multiple_station_degradation_dependency_groups = 0_usize;
        for (dependency, accumulator) in dependency_accumulators {
            let multiple_station_degradation_observed = accumulator.affected_stations.len() >= 2;
            if multiple_station_degradation_observed {
                checked_increment(&mut multiple_station_degradation_dependency_groups)?;
            }
            dependencies.push(DependencyHealthAggregateSummary {
                dependency,
                counts: accumulator.counts,
                expected_unique_stations: accumulator.expected_stations.len(),
                current_unique_stations: accumulator.current_stations.len(),
                degraded_or_ineligible_current_unique_stations: accumulator
                    .affected_stations
                    .len(),
                multiple_station_degradation_observed,
                complete_current_exposure: complete_current_exposure(accumulator.counts),
                cause_attribution: CommonModeCauseAttribution::NotInferredObservationOnly,
                independence: InfrastructureIndependenceAssessment::UnavailableRequiresReviewedDependencyModel,
                automatic_weight_change: false,
                numeric_station_weight_emitted: false,
            });
        }

        let input_lineage_sha256 = hash_json(
            b"eew-station-provider-health-input-lineage-v1\0",
            &(self.registry_sha256, observed_at, &path_summaries, &trigger),
            StationProviderHealthAggregationError::SnapshotSerialization,
        )?;
        let snapshot_sha256 = hash_json(
            b"eew-station-provider-health-snapshot-v1\0",
            &(
                self.config,
                self.registry_sha256,
                &trigger,
                observed_at,
                state_reset,
                &stations,
                &dependencies,
                overall,
                multiple_station_degradation_dependency_groups,
                input_lineage_sha256,
            ),
            StationProviderHealthAggregationError::SnapshotSerialization,
        )?;
        Ok(StationProviderHealthAggregationSnapshot {
            schema_version: "eew.station-provider-health-aggregation.snapshot/1",
            aggregation_identity: STATION_PROVIDER_HEALTH_AGGREGATION_IDENTITY,
            config: self.config,
            registry_sha256: self.registry_sha256,
            trigger,
            snapshot_monotonic: observed_at,
            state_reset,
            registered_paths: path_summaries,
            stations,
            dependencies,
            overall_counts: overall,
            multiple_station_degradation_dependency_groups,
            input_lineage_sha256,
            snapshot_sha256,
            caller_declared_registry: true,
            explicit_tick_required_for_staleness: true,
            waveform_correlation_used_to_infer_dependencies: false,
            cause_attribution: CommonModeCauseAttribution::NotInferredObservationOnly,
            independence:
                InfrastructureIndependenceAssessment::UnavailableRequiresReviewedDependencyModel,
            existing_categorical_recommendations_preserved: true,
            automatic_weight_change: false,
            numeric_station_weight_emitted: false,
            sample_values_displayed: false,
            experimental: true,
            warning_capability: false,
            qualification: "bounded causal aggregation of explicit health evidence and caller-declared dependency identities; not fault attribution, infrastructure-independence proof, calibrated station weighting, scientific accuracy, or operational qualification",
        })
    }
}

fn validate_dependency_identifier(
    identifier: &str,
) -> Result<(), StationProviderHealthAggregationError> {
    if identifier.is_empty() {
        return Err(
            StationProviderHealthAggregationError::InvalidDependencyIdentifier {
                reason: "value is empty",
            },
        );
    }
    if identifier.len() > MAX_SHARED_INFRASTRUCTURE_IDENTIFIER_BYTES {
        return Err(
            StationProviderHealthAggregationError::InvalidDependencyIdentifier {
                reason: "value exceeds 255 bytes",
            },
        );
    }
    if identifier.trim() != identifier {
        return Err(
            StationProviderHealthAggregationError::InvalidDependencyIdentifier {
                reason: "leading or trailing whitespace is not allowed",
            },
        );
    }
    if !identifier.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(
            StationProviderHealthAggregationError::InvalidDependencyIdentifier {
                reason: "only exact printable ASCII without whitespace is supported",
            },
        );
    }
    Ok(())
}

fn validate_health_summary(
    health: &HealthAssessedComponentWindowSummary,
) -> Result<(), StationProviderHealthAggregationError> {
    if health.schema_version != "eew.health-assessed-component-window.summary/2"
        || health.analyzer_identity != WAVEFORM_HEALTH_ANALYZER_IDENTITY
        || health.channels.len() != health.component_window.component_count
        || health.component_window.schema_version != "eew.component-window.summary/2"
        || health.component_window.assembler_identity != "eew-core/component-assembler/2"
        || health.component_window.components.len() != health.component_window.component_count
        || health.component_window.record_start_utc
            >= health.component_window.record_end_exclusive_utc
        || !health.component_window.original_records_retained
        || health.component_window.sample_values_displayed
        || !health.component_window.experimental
        || health.component_window.warning_capability
        || !health.original_records_retained
        || health.sample_values_displayed
        || !health.experimental
        || health.warning_capability
    {
        return Err(StationProviderHealthAggregationError::HealthSummaryMismatch);
    }
    let observed_channel_count = health
        .station_health
        .healthy_channels
        .checked_add(health.station_health.unknown_channels)
        .and_then(|value| value.checked_add(health.station_health.degraded_channels))
        .and_then(|value| value.checked_add(health.station_health.ineligible_channels))
        .ok_or(StationProviderHealthAggregationError::CountOverflow)?;
    if observed_channel_count != health.channels.len() {
        return Err(StationProviderHealthAggregationError::HealthSummaryMismatch);
    }
    let mut expected_level = match health.component_window.eligibility {
        ComponentEligibility::Eligible => WaveformHealthLevel::Healthy,
        ComponentEligibility::Degraded => WaveformHealthLevel::Degraded,
        ComponentEligibility::Ineligible => WaveformHealthLevel::Ineligible,
    };
    let mut expected_detection = match health.component_window.eligibility {
        ComponentEligibility::Eligible => HealthUseRecommendation::NoRestriction,
        ComponentEligibility::Degraded => HealthUseRecommendation::Downweight,
        ComponentEligibility::Ineligible => HealthUseRecommendation::Exclude,
    };
    let mut expected_amplitude = expected_detection;
    let mut level_counts = [0_usize; 4];
    for (channel, component) in health
        .channels
        .iter()
        .zip(&health.component_window.components)
    {
        if channel.schema_version != "eew.channel-waveform-health.summary/2"
            || channel.analyzer_identity != WAVEFORM_HEALTH_ANALYZER_IDENTITY
            || channel.capture_record_id != component.normalization.capture_record_id
            || channel.canonical_source != component.normalization.canonical_source
            || !channel.original_samples_retained
            || channel.sample_values_displayed
            || !channel.experimental
            || channel.warning_capability
        {
            return Err(StationProviderHealthAggregationError::HealthSummaryMismatch);
        }
        let processing_eligible = component.processing.continuous_processing_eligible;
        if matches!(channel.availability, WaveformHealthAvailability::Available)
            != processing_eligible
            || matches!(
                channel.availability,
                WaveformHealthAvailability::Unavailable { .. }
            ) && (channel.level != WaveformHealthLevel::Ineligible
                || channel.detection_recommendation != HealthUseRecommendation::Exclude
                || channel.amplitude_recommendation != HealthUseRecommendation::Exclude)
        {
            return Err(StationProviderHealthAggregationError::HealthSummaryMismatch);
        }
        checked_increment(&mut level_counts[level_rank(channel.level)])?;
        if level_rank(channel.level) > level_rank(expected_level) {
            expected_level = channel.level;
        }
        expected_detection = expected_detection.max(channel.detection_recommendation);
        expected_amplitude = expected_amplitude.max(channel.amplitude_recommendation);
    }
    if level_counts
        != [
            health.station_health.healthy_channels,
            health.station_health.unknown_channels,
            health.station_health.degraded_channels,
            health.station_health.ineligible_channels,
        ]
        || expected_level != health.station_health.level
        || expected_detection != health.station_health.detection_recommendation
        || expected_amplitude != health.station_health.amplitude_recommendation
    {
        return Err(StationProviderHealthAggregationError::HealthSummaryMismatch);
    }
    Ok(())
}

fn validate_coherence_summary(
    health: &HealthAssessedComponentWindowSummary,
    coherence: Option<&ComponentCoherenceWindowSummary>,
) -> Result<
    (
        ComponentCorrelationAggregationState,
        Option<ContentHash>,
        Option<ContentHash>,
    ),
    StationProviderHealthAggregationError,
> {
    let Some(coherence) = coherence else {
        return Ok((
            ComponentCorrelationAggregationState::NotSupplied,
            None,
            None,
        ));
    };
    let coherence_health = &coherence
        .orientation_window
        .resampling_window
        .correction_window
        .health_assessed_window;
    if coherence_health != health
        || coherence.sample_values_displayed
        || !coherence.experimental
        || coherence.warning_capability
        || coherence.numeric_station_weight_emitted
    {
        return Err(StationProviderHealthAggregationError::CoherenceSummaryMismatch);
    }
    let state = match coherence.availability {
        ComponentCoherenceAvailability::Available { .. } => {
            ComponentCorrelationAggregationState::Available
        }
        ComponentCoherenceAvailability::Unavailable { .. } => {
            ComponentCorrelationAggregationState::Unavailable
        }
    };
    let summary_sha256 = hash_json(
        b"eew-station-provider-health-input-coherence-v1\0",
        coherence,
        StationProviderHealthAggregationError::InputSerialization,
    )?;
    Ok((state, Some(summary_sha256), coherence.observation_sha256))
}

fn update_accumulator(
    accumulator: &mut AggregateAccumulator,
    station: &PhysicalStationIdentity,
    exposure: &RegisteredStationPathExposure,
) -> Result<(), StationProviderHealthAggregationError> {
    accumulator.expected_stations.insert(station.clone());
    update_counts(&mut accumulator.counts, exposure)?;
    if let RegisteredStationPathExposure::Current { observation, .. } = exposure {
        accumulator.current_stations.insert(station.clone());
        if matches!(
            observation.station_health_level,
            WaveformHealthLevel::Degraded | WaveformHealthLevel::Ineligible
        ) {
            accumulator.affected_stations.insert(station.clone());
        }
    }
    Ok(())
}

fn update_counts(
    counts: &mut HealthExposureCounts,
    exposure: &RegisteredStationPathExposure,
) -> Result<(), StationProviderHealthAggregationError> {
    checked_increment(&mut counts.expected_paths)?;
    match exposure {
        RegisteredStationPathExposure::NeverObserved => {
            checked_increment(&mut counts.never_observed_paths)?;
        }
        RegisteredStationPathExposure::Stale { .. } => {
            checked_increment(&mut counts.stale_paths)?;
        }
        RegisteredStationPathExposure::Current { observation, .. } => {
            checked_increment(&mut counts.current_paths)?;
            if observation.station_health_level == WaveformHealthLevel::Ineligible
                || observation.existing_detection_recommendation == HealthUseRecommendation::Exclude
                || observation.existing_amplitude_recommendation == HealthUseRecommendation::Exclude
            {
                checked_increment(&mut counts.excluded_current_paths)?;
            }
            match observation.station_health_level {
                WaveformHealthLevel::Healthy => {
                    checked_increment(&mut counts.healthy_current_paths)?;
                }
                WaveformHealthLevel::Unknown => {
                    checked_increment(&mut counts.unknown_current_paths)?;
                }
                WaveformHealthLevel::Degraded => {
                    checked_increment(&mut counts.degraded_current_paths)?;
                }
                WaveformHealthLevel::Ineligible => {
                    checked_increment(&mut counts.ineligible_current_paths)?;
                }
            }
            match observation.component_correlation_state {
                ComponentCorrelationAggregationState::NotSupplied => {
                    checked_increment(&mut counts.correlation_not_supplied_current_paths)?;
                }
                ComponentCorrelationAggregationState::Available => {
                    checked_increment(&mut counts.correlation_available_current_paths)?;
                }
                ComponentCorrelationAggregationState::Unavailable => {
                    checked_increment(&mut counts.correlation_unavailable_current_paths)?;
                }
            }
        }
    }
    Ok(())
}

const fn complete_current_exposure(counts: HealthExposureCounts) -> bool {
    counts.expected_paths > 0
        && counts.current_paths == counts.expected_paths
        && counts.stale_paths == 0
        && counts.never_observed_paths == 0
}

const fn level_rank(level: WaveformHealthLevel) -> usize {
    match level {
        WaveformHealthLevel::Healthy => 0,
        WaveformHealthLevel::Unknown => 1,
        WaveformHealthLevel::Degraded => 2,
        WaveformHealthLevel::Ineligible => 3,
    }
}

fn hash_json(
    domain: &[u8],
    value: &impl Serialize,
    serialization_error: StationProviderHealthAggregationError,
) -> Result<ContentHash, StationProviderHealthAggregationError> {
    let bytes = serde_json::to_vec(value).map_err(|_| serialization_error)?;
    let mut hasher = Sha256::new();
    hasher.update(domain);
    hasher.update(bytes);
    Ok(ContentHash::from_bytes(hasher.finalize().into()))
}

fn checked_increment(value: &mut usize) -> Result<(), StationProviderHealthAggregationError> {
    *value = value
        .checked_add(1)
        .ok_or(StationProviderHealthAggregationError::CountOverflow)?;
    Ok(())
}

fn bump(value: &mut u64) -> Result<(), StationProviderHealthAggregationError> {
    *value = value
        .checked_add(1)
        .ok_or(StationProviderHealthAggregationError::CounterOverflow)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configuration_and_declared_dependency_identity_are_bounded() {
        assert!(matches!(
            StationProviderHealthAggregationConfig::new(999_999, 1, 0, 1),
            Err(StationProviderHealthAggregationError::InvalidConfig { .. })
        ));
        assert!(matches!(
            StationProviderHealthAggregationConfig::new(1_000_000, 0, 0, 1),
            Err(StationProviderHealthAggregationError::InvalidConfig { .. })
        ));
        assert!(matches!(
            StationProviderHealthAggregationConfig::new(1_000_000, 1, 65, 1),
            Err(StationProviderHealthAggregationError::InvalidConfig { .. })
        ));
        assert!(matches!(
            SharedInfrastructureDependency::new(
                SharedInfrastructureDependencyKind::Clock,
                " clock-a"
            ),
            Err(StationProviderHealthAggregationError::InvalidDependencyIdentifier { .. })
        ));
        let dependency = SharedInfrastructureDependency::new(
            SharedInfrastructureDependencyKind::Power,
            "power-domain-a",
        );
        assert!(dependency.is_ok());
    }

    #[test]
    fn complete_exposure_requires_every_registered_path_to_be_current() {
        assert!(!complete_current_exposure(HealthExposureCounts::default()));
        assert!(complete_current_exposure(HealthExposureCounts {
            expected_paths: 2,
            current_paths: 2,
            ..HealthExposureCounts::default()
        }));
        assert!(!complete_current_exposure(HealthExposureCounts {
            expected_paths: 2,
            current_paths: 1,
            stale_paths: 1,
            ..HealthExposureCounts::default()
        }));
    }
}
