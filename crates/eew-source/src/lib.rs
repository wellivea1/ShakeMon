//! Scoped development association and point-source fitting at declared depths.
//!
//! Consensus maximizes distinct station support, then minimizes arrival residual
//! RMS under the declared constant-velocity reference. It is deterministic and
//! bounded, not probabilistic or calibrated. Provider event IDs, header origin,
//! geometry and quality scores are deliberately absent from the fit interface.
//! Event identities and lifecycle remain the consuming backend owner's job.

pub mod ground_motion;
pub mod motion_envelope;
pub mod site_policy;

use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use eew_domain::UtcTimestamp;
use eew_products::{
    arrival::{Phase, VelocityModel},
    geometry::{GeoPoint, great_circle_km},
    grid::Grid,
};
use serde::{Deserialize, Serialize};

/// Versioned search behavior; omission preserves the released coarse gate.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchStrategy {
    #[default]
    CoarseConsensusV1,
    /// A bounded exploratory beam may refine points that are not yet accepted.
    RefineSeedBeamV1,
    /// Revalidate still-admitted support from earlier fits alongside the beam.
    RevalidatePreviousFitsV1,
}

impl SearchStrategy {
    fn is_legacy(&self) -> bool {
        *self == Self::CoarseConsensusV1
    }
}

/// Explicit development model, scope, support and work limits.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceConfig {
    pub model: VelocityModel,
    pub grid: Grid,
    pub fixed_depth_km: f64,
    /// Other discrete depths searched with the primary fixed depth. Equal
    /// fits retain the primary depth or the earliest additional depth listed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub additional_depths_km: Vec<f64>,
    pub residual_tolerance_s: f64,
    pub minimum_stations: usize,
    pub maximum_hypotheses: usize,
    pub maximum_observations: usize,
    pub maximum_distance_km: f64,
    pub refinement_rounds: u32,
    pub maximum_evaluations: u64,
    /// Explicit opt-in; the legacy serialized configuration remains unchanged.
    #[serde(default, skip_serializing_if = "SearchStrategy::is_legacy")]
    pub search_strategy: SearchStrategy,
}

impl SourceConfig {
    /// Validate deserialized values before any search/allocation.
    pub fn validate(&self) -> Result<(), SourceError> {
        let grid = &self.grid;
        Grid::new(
            grid.grid_id.clone(),
            grid.min_latitude_deg(),
            grid.max_latitude_deg(),
            grid.min_longitude_deg(),
            grid.max_longitude_deg(),
            grid.rows(),
            grid.columns(),
        )
        .map_err(|_| SourceError::InvalidConfig("grid"))?;
        VelocityModel::new(
            &self.model.model_id,
            self.model.velocity(Phase::P),
            self.model.velocity(Phase::S),
            self.model.fractional_uncertainty(),
        )
        .map_err(|_| SourceError::InvalidConfig("velocity model"))?;
        if grid.crs != "EPSG:4326"
            || grid.grid_id.is_empty()
            || grid.grid_id.len() > 128
            || self.model.model_id.is_empty()
            || self.model.model_id.len() > 128
            || self.model.velocity(Phase::S) < 0.1
            || self.model.velocity(Phase::P) > 50.0
            || grid.rows() < 2
            || grid.columns() < 2
            || grid.cell_count() > 4096
            || !(0.0..=80.0).contains(&self.fixed_depth_km)
            || !(0.000001..=10.0).contains(&self.residual_tolerance_s)
            || !(4..=64).contains(&self.minimum_stations)
            || !(1..=8).contains(&self.maximum_hypotheses)
            || !(self.minimum_stations..=256).contains(&self.maximum_observations)
            || !(1.0..=1000.0).contains(&self.maximum_distance_km)
            || self.refinement_rounds > 6
            || !(1..=10_000_000).contains(&self.maximum_evaluations)
        {
            return Err(SourceError::InvalidConfig("scope/support/work limits"));
        }
        if self.additional_depths_km.len() > 7 {
            return Err(SourceError::InvalidConfig("at most eight depth candidates"));
        }
        for (index, depth) in self.additional_depths_km.iter().enumerate() {
            if !(0.0..=80.0).contains(depth)
                || std::slice::from_ref(&self.fixed_depth_km).contains(depth)
                || self.additional_depths_km[..index].contains(depth)
            {
                return Err(SourceError::InvalidConfig(
                    "unique depth candidates in 0..=80 km",
                ));
            }
        }
        Ok(())
    }

    fn contains(&self, point: &GeoPoint) -> bool {
        (self.grid.min_latitude_deg()..=self.grid.max_latitude_deg())
            .contains(&point.latitude_deg())
            && (self.grid.min_longitude_deg()..=self.grid.max_longitude_deg())
                .contains(&point.longitude_deg())
    }
}

/// Only the actual onset, phase and admitted receiver geometry enter the fit.
#[derive(Clone, Debug, PartialEq)]
pub struct Observation {
    pub id: String,
    /// Network/station identity, not a channel count masquerading as station support.
    pub station_id: String,
    pub onset_utc: UtcTimestamp,
    pub phase: Phase,
    pub receiver: GeoPoint,
}

/// A deterministic fit; calibrated uncertainty is unavailable.
#[derive(Clone, Debug, PartialEq)]
pub struct LocatedHypothesis {
    pub hypocenter: GeoPoint,
    pub origin_utc: UtcTimestamp,
    pub observation_ids: Vec<String>,
    pub residual_seconds: Vec<(String, f64)>,
    pub distinct_stations: usize,
    pub rms_seconds: f64,
    pub azimuthal_gap_degrees: f64,
    pub near_scope_boundary: bool,
    pub search_scale_km: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AssociationResult {
    pub hypotheses: Vec<LocatedHypothesis>,
    pub unassigned_ids: Vec<String>,
    pub out_of_scope_ids: Vec<String>,
    pub evaluations: u64,
}

#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum SourceError {
    #[error("invalid source configuration: {0}")]
    InvalidConfig(&'static str),
    #[error("invalid source observation: {0}")]
    InvalidObservation(&'static str),
    #[error("source observation/work capacity exceeded")]
    CapacityExceeded,
    /// The numerical search reached its configured evaluation limit.
    #[error("source observation/work capacity exceeded")]
    EvaluationBudgetExceeded,
    #[error("source computation deadline exceeded; no partial result")]
    DeadlineExceeded,
    #[error("source time calculation is outside the supported range")]
    TimeRange,
}

#[derive(Clone)]
struct Candidate {
    position: GeoPoint,
    origin_relative_s: f64,
    indices: Vec<usize>,
    stations: usize,
    rms: f64,
}

fn better(candidate: &Candidate, previous: &Candidate) -> bool {
    candidate.stations > previous.stations
        || (candidate.stations == previous.stations
            && (candidate.indices.len() > previous.indices.len()
                || (candidate.indices.len() == previous.indices.len()
                    && candidate.rms.total_cmp(&previous.rms).is_lt())))
}

#[expect(
    clippy::cast_precision_loss,
    reason = "validated observation span is at most one hour, below exact f64 integer nanoseconds"
)]
fn relative_seconds(time: UtcTimestamp, anchor: UtcTimestamp) -> f64 {
    (time.unix_nanos() - anchor.unix_nanos()) as f64 / 1_000_000_000.0
}

fn inferred_origins(
    position: GeoPoint,
    observations: &[&Observation],
    anchor: UtcTimestamp,
    config: &SourceConfig,
    evaluations: &mut u64,
) -> Result<Vec<(f64, usize)>, SourceError> {
    let mut origins = Vec::new();
    for (index, observation) in observations.iter().enumerate() {
        *evaluations = evaluations
            .checked_add(1)
            .ok_or(SourceError::CapacityExceeded)?;
        if *evaluations > config.maximum_evaluations {
            return Err(SourceError::EvaluationBudgetExceeded);
        }
        let surface_arc_km = great_circle_km(&position, &observation.receiver);
        if surface_arc_km > config.maximum_distance_km {
            continue;
        }
        let travel = config.model.travel_time_for_surface_arc_s(
            observation.phase,
            surface_arc_km,
            observation.receiver.depth_km() - position.depth_km(),
        );
        let inferred = relative_seconds(observation.onset_utc, anchor) - travel;
        if !inferred.is_finite() {
            return Err(SourceError::InvalidObservation("non-finite travel time"));
        }
        origins.push((inferred, index));
    }
    origins.sort_by(|a, b| {
        a.0.total_cmp(&b.0)
            .then_with(|| observations[a.1].id.cmp(&observations[b.1].id))
    });
    Ok(origins)
}

fn consensus(
    position: GeoPoint,
    observations: &[&Observation],
    origins: &[(f64, usize)],
    config: &SourceConfig,
) -> Option<Candidate> {
    let mut best = None;
    let last_start = origins.len().checked_sub(config.minimum_stations)?;
    for start in 0..=last_start {
        let limit = origins[start].0 + 2.0 * config.residual_tolerance_s;
        let end = start + origins[start..].partition_point(|entry| entry.0 <= limit);
        if end - start < config.minimum_stations {
            continue;
        }
        let middle = (origins[start].0 + origins[end - 1].0) / 2.0;
        let mut chosen: BTreeMap<(&str, &str), (f64, usize)> = BTreeMap::new();
        for &(origin, index) in &origins[start..end] {
            let observation = observations[index];
            let key = (observation.station_id.as_str(), observation.phase.label());
            let replace = chosen
                .get(&key)
                .is_none_or(|previous| (origin - middle).abs() < (previous.0 - middle).abs());
            if replace {
                chosen.insert(key, (origin, index));
            }
        }
        // Map values remain in station/phase order when a residual is removed.
        let mut selected: Vec<_> = chosen.into_values().collect();
        loop {
            let stations = selected
                .chunk_by(|&(_, left), &(_, right)| {
                    observations[left].station_id == observations[right].station_id
                })
                .count();
            if stations < config.minimum_stations {
                break;
            }
            let origin =
                selected.iter().map(|&(origin, _)| origin).sum::<f64>() / count_f64(selected.len());
            let Some((worst, residual)) = selected
                .iter()
                .enumerate()
                .map(|(i, &(value, _))| (i, (value - origin).abs()))
                .max_by(|a, b| a.1.total_cmp(&b.1))
            else {
                break;
            };
            if residual > config.residual_tolerance_s {
                selected.remove(worst);
                continue;
            }
            let rms = (selected
                .iter()
                .map(|&(value, _)| (value - origin).powi(2))
                .sum::<f64>()
                / count_f64(selected.len()))
            .sqrt();
            let candidate = Candidate {
                position,
                origin_relative_s: origin,
                indices: selected.iter().map(|&(_, i)| i).collect(),
                stations,
                rms,
            };
            if best.as_ref().is_none_or(|old| better(&candidate, old)) {
                best = Some(candidate);
            }
            break;
        }
    }
    best
}

fn count_f64(count: usize) -> f64 {
    f64::from(u32::try_from(count).unwrap_or(u32::MAX))
}

// Part of RefineSeedBeamV1's declared algorithm, not an acceptance threshold.
const EXPLORATORY_BEAM_WIDTH: usize = 4;

#[derive(Clone)]
struct ExplorationSeed {
    position: GeoPoint,
    spread: f64,
    rms: f64,
}

fn seed_order(a: &ExplorationSeed, b: &ExplorationSeed) -> std::cmp::Ordering {
    a.spread
        .total_cmp(&b.spread)
        .then_with(|| a.rms.total_cmp(&b.rms))
        .then_with(|| {
            a.position
                .latitude_deg()
                .total_cmp(&b.position.latitude_deg())
        })
        .then_with(|| {
            a.position
                .longitude_deg()
                .total_cmp(&b.position.longitude_deg())
        })
}

/// Find a promising origin cluster without claiming that it passes consensus.
/// One representative per station prevents repeated channels/phases from
/// manufacturing seed support. This ranking guides exploration only; the
/// unchanged consensus function is the sole acceptance boundary.
fn exploration_seed(
    position: GeoPoint,
    observations: &[&Observation],
    origins: &[(f64, usize)],
    minimum_stations: usize,
) -> Option<ExplorationSeed> {
    let mut best = None;
    let last_start = origins.len().checked_sub(minimum_stations)?;
    for start in 0..=last_start {
        let mut stations = BTreeSet::new();
        let mut end = start;
        while end < origins.len() && stations.len() < minimum_stations {
            stations.insert(observations[origins[end].1].station_id.as_str());
            end += 1;
        }
        if stations.len() < minimum_stations {
            break;
        }
        let middle = (origins[start].0 + origins[end - 1].0) / 2.0;
        let mut chosen: BTreeMap<&str, f64> = BTreeMap::new();
        for &(origin, index) in &origins[start..end] {
            let station = observations[index].station_id.as_str();
            if chosen
                .get(station)
                .is_none_or(|old| (origin - middle).abs() < (*old - middle).abs())
            {
                chosen.insert(station, origin);
            }
        }
        let mean = chosen.values().sum::<f64>() / count_f64(chosen.len());
        let lower = chosen.values().copied().fold(f64::INFINITY, f64::min);
        let upper = chosen.values().copied().fold(f64::NEG_INFINITY, f64::max);
        let seed = ExplorationSeed {
            position,
            spread: upper - lower,
            rms: (chosen
                .values()
                .map(|value| (value - mean).powi(2))
                .sum::<f64>()
                / count_f64(chosen.len()))
            .sqrt(),
        };
        if best
            .as_ref()
            .is_none_or(|old| seed_order(&seed, old).is_lt())
        {
            best = Some(seed);
        }
    }
    best
}

fn retain_seed(seeds: &mut Vec<ExplorationSeed>, seed: ExplorationSeed) {
    if seeds.iter().any(|old| old.position == seed.position) {
        return;
    }
    seeds.push(seed);
    seeds.sort_by(seed_order);
    seeds.truncate(EXPLORATORY_BEAM_WIDTH);
}

#[derive(Default)]
struct SearchResult {
    accepted: Option<Candidate>,
    seeds: Vec<ExplorationSeed>,
}

fn search(
    (grid, depth_km): (&Grid, f64),
    observations: &[&Observation],
    anchor: UtcTimestamp,
    config: &SourceConfig,
    evaluations: &mut u64,
    deadline: Option<Instant>,
    collect_seeds: bool,
) -> Result<SearchResult, SourceError> {
    let mut result = SearchResult::default();
    for point in grid
        .cell_centers()
        .map_err(|_| SourceError::InvalidConfig("grid centers"))?
    {
        if deadline.is_some_and(|cut| Instant::now() >= cut) {
            return Err(SourceError::DeadlineExceeded);
        }
        let position = GeoPoint::new(point.latitude_deg(), point.longitude_deg(), depth_km)
            .map_err(|_| SourceError::InvalidConfig("source geometry"))?;
        let origins = inferred_origins(position, observations, anchor, config, evaluations)?;
        if let Some(candidate) = consensus(position, observations, &origins, config)
            && result
                .accepted
                .as_ref()
                .is_none_or(|old| better(&candidate, old))
        {
            result.accepted = Some(candidate);
        }
        if collect_seeds
            && let Some(seed) =
                exploration_seed(position, observations, &origins, config.minimum_stations)
        {
            retain_seed(&mut result.seeds, seed);
        }
    }
    Ok(result)
}

fn refinement_grid(
    position: &GeoPoint,
    lat_step: f64,
    lon_step: f64,
    config: &SourceConfig,
) -> Result<Grid, SourceError> {
    Grid::new(
        "source-refinement",
        (position.latitude_deg() - lat_step).max(config.grid.min_latitude_deg()),
        (position.latitude_deg() + lat_step).min(config.grid.max_latitude_deg()),
        (position.longitude_deg() - lon_step).max(config.grid.min_longitude_deg()),
        (position.longitude_deg() + lon_step).min(config.grid.max_longitude_deg()),
        11,
        11,
    )
    .map_err(|_| SourceError::InvalidConfig("refinement grid"))
}

struct RefinedCandidate {
    candidate: Candidate,
    steps: (f64, f64),
    rounds: u32,
}

/// Bounded heuristic fallback, not exhaustive search or calibrated coverage.
/// At most four exploratory seeds survive each round; no seed is published.
/// Every visited point shares the same charged origin calculation and exact
/// acceptance test as legacy search. Exhausted work/deadlines propagate rather
/// than returning an accepted prefix from an incomplete search round.
fn refine_seeds(
    mut seeds: Vec<ExplorationSeed>,
    observations: &[&Observation],
    anchor: UtcTimestamp,
    config: &SourceConfig,
    evaluations: &mut u64,
    deadline: Option<Instant>,
    mut steps: (f64, f64),
) -> Result<Option<RefinedCandidate>, SourceError> {
    for round in 0..config.refinement_rounds {
        let mut accepted = None;
        let mut next = Vec::new();
        for seed in seeds {
            let grid = refinement_grid(&seed.position, steps.0, steps.1, config)?;
            let result = search(
                (&grid, seed.position.depth_km()),
                observations,
                anchor,
                config,
                evaluations,
                deadline,
                true,
            )?;
            if let Some(candidate) = result.accepted
                && accepted.as_ref().is_none_or(|old| better(&candidate, old))
            {
                accepted = Some(candidate);
            }
            for seed in result.seeds {
                retain_seed(&mut next, seed);
            }
        }
        steps.0 *= 2.0 / 11.0;
        steps.1 *= 2.0 / 11.0;
        if let Some(candidate) = accepted {
            return Ok(Some(RefinedCandidate {
                candidate,
                steps,
                rounds: round + 1,
            }));
        }
        if next.is_empty() {
            break;
        }
        seeds = next;
    }
    Ok(None)
}

fn fit_at_depth(
    depth_km: f64,
    observations: &[&Observation],
    anchor: UtcTimestamp,
    config: &SourceConfig,
    evaluations: &mut u64,
    deadline: Option<Instant>,
) -> Result<Option<RefinedCandidate>, SourceError> {
    let explore =
        config.search_strategy != SearchStrategy::CoarseConsensusV1 && config.refinement_rounds > 0;
    let coarse = search(
        (&config.grid, depth_km),
        observations,
        anchor,
        config,
        evaluations,
        deadline,
        explore,
    )?;
    let lat_step = (config.grid.max_latitude_deg() - config.grid.min_latitude_deg())
        / f64::from(config.grid.rows());
    let lon_step = (config.grid.max_longitude_deg() - config.grid.min_longitude_deg())
        / f64::from(config.grid.columns());
    let mut fit = match coarse.accepted {
        Some(candidate) => RefinedCandidate {
            candidate,
            steps: (lat_step, lon_step),
            rounds: 0,
        },
        None if explore => {
            let Some(fit) = refine_seeds(
                coarse.seeds,
                observations,
                anchor,
                config,
                evaluations,
                deadline,
                (lat_step, lon_step),
            )?
            else {
                return Ok(None);
            };
            fit
        }
        None => return Ok(None),
    };
    for _ in fit.rounds..config.refinement_rounds {
        let grid = refinement_grid(&fit.candidate.position, fit.steps.0, fit.steps.1, config)?;
        if let Some(refined) = search(
            (&grid, depth_km),
            observations,
            anchor,
            config,
            evaluations,
            deadline,
            false,
        )?
        .accepted
            && better(&refined, &fit.candidate)
        {
            fit.candidate = refined;
        }
        fit.steps.0 *= 2.0 / 11.0;
        fit.steps.1 *= 2.0 / 11.0;
    }
    Ok(Some(fit))
}

fn revalidate_previous_fit(
    prior: &LocatedHypothesis,
    observations: &[&Observation],
    anchor: UtcTimestamp,
    config: &SourceConfig,
    evaluations: &mut u64,
    deadline: Option<Instant>,
) -> Result<Option<RefinedCandidate>, SourceError> {
    let position = prior.hypocenter;
    let depth = position.depth_km();
    if !config.contains(&position)
        || !(std::slice::from_ref(&config.fixed_depth_km).contains(&depth)
            || config.additional_depths_km.contains(&depth))
    {
        return Ok(None);
    }
    let assigned: BTreeSet<_> = prior.observation_ids.iter().map(String::as_str).collect();
    let still_available: BTreeSet<_> = observations
        .iter()
        .filter(|observation| assigned.contains(observation.id.as_str()))
        .map(|observation| observation.station_id.as_str())
        .collect();
    if still_available.len() < config.minimum_stations {
        return Ok(None);
    }
    if deadline.is_some_and(|cut| Instant::now() >= cut) {
        return Err(SourceError::DeadlineExceeded);
    }
    let origins = inferred_origins(position, observations, anchor, config, evaluations)?;
    let remaining_support: Vec<_> = origins
        .iter()
        .copied()
        .filter(|&(_, index)| assigned.contains(observations[index].id.as_str()))
        .collect();
    let Some(mut candidate) = consensus(position, observations, &remaining_support, config) else {
        return Ok(None);
    };
    if let Some(extended) = consensus(position, observations, &origins, config)
        && extended
            .indices
            .iter()
            .any(|&index| assigned.contains(observations[index].id.as_str()))
        && better(&extended, &candidate)
    {
        candidate = extended;
    }
    let mut steps = (
        (config.grid.max_latitude_deg() - config.grid.min_latitude_deg())
            / f64::from(config.grid.rows()),
        (config.grid.max_longitude_deg() - config.grid.min_longitude_deg())
            / f64::from(config.grid.columns()),
    );
    for _ in 0..config.refinement_rounds {
        steps.0 *= 2.0 / 11.0;
        steps.1 *= 2.0 / 11.0;
    }
    Ok(Some(RefinedCandidate {
        candidate,
        steps,
        rounds: config.refinement_rounds,
    }))
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "rounded relative time is explicitly bounded to 1e14 ns and converted with checked UTC addition"
)]
fn origin_timestamp(anchor: UtcTimestamp, seconds: f64) -> Result<UtcTimestamp, SourceError> {
    let nanos = (seconds * 1_000_000_000.0).round();
    if !nanos.is_finite() || nanos.abs() > 100_000_000_000_000.0 {
        return Err(SourceError::TimeRange);
    }
    let value = anchor
        .unix_nanos()
        .checked_add(nanos as i64)
        .ok_or(SourceError::TimeRange)?;
    UtcTimestamp::from_unix_nanos(value).map_err(|_| SourceError::TimeRange)
}

fn azimuthal_gap(position: &GeoPoint, observations: &[&Observation], indices: &[usize]) -> f64 {
    let mut stations = BTreeMap::new();
    for &index in indices {
        let observation = observations[index];
        let receiver = &observation.receiver;
        let delta = (receiver.longitude_deg() - position.longitude_deg()).to_radians();
        let a = position.latitude_deg().to_radians();
        let b = receiver.latitude_deg().to_radians();
        let bearing = (delta.sin() * b.cos())
            .atan2(a.cos() * b.sin() - a.sin() * b.cos() * delta.cos())
            .to_degrees()
            .rem_euclid(360.0);
        stations.insert(&observation.station_id, bearing);
    }
    let mut bearings: Vec<_> = stations.into_values().collect();
    bearings.sort_by(f64::total_cmp);
    let Some(first) = bearings.first() else {
        return 360.0;
    };
    let Some(last) = bearings.last() else {
        return 360.0;
    };
    bearings
        .windows(2)
        .map(|pair| pair[1] - pair[0])
        .fold(first + 360.0 - last, f64::max)
}

/// Associate the currently available observations into several independent fits.
/// No provider event grouping or source parameters are accepted by this API.
///
/// # Errors
/// Invalid configuration/identity/time or exceeded work returns no partial result.
pub fn associate(
    observations: &[Observation],
    config: &SourceConfig,
) -> Result<AssociationResult, SourceError> {
    associate_with_previous(observations, config, &[], None)
}

/// Same scientific operator, with cooperative grid/refinement deadline refusal.
pub fn associate_with_deadline(
    observations: &[Observation],
    config: &SourceConfig,
    deadline: Instant,
) -> Result<AssociationResult, SourceError> {
    associate_with_previous(observations, config, &[], Some(deadline))
}

/// Compare fresh fits with candidates from the locator's own active fits.
///
/// Only `RevalidatePreviousFitsV1` may use previous fits. It recomputes the
/// origin and residuals at each previous location using current observations.
/// A previous fit must still have sufficient original support. The usual
/// ranking, distance and work limits apply to the complete result.
///
/// # Errors
/// Invalid configuration or exhausted work returns no partial result.
pub fn associate_with_previous(
    observations: &[Observation],
    config: &SourceConfig,
    previous: &[&LocatedHypothesis],
    deadline: Option<Instant>,
) -> Result<AssociationResult, SourceError> {
    associate_with_evaluation_budget_detail(observations, config, previous, deadline).map_err(
        |failure| match failure {
            SourceError::EvaluationBudgetExceeded => SourceError::CapacityExceeded,
            other => other,
        },
    )
}

/// As above, preserving evaluation-budget exhaustion separately from invalid
/// input size or other capacity failures for a bounded caller retry.
///
/// # Errors
/// Invalid configuration, deadlines and exhausted work return no partial fit.
pub fn associate_with_evaluation_budget_detail(
    observations: &[Observation],
    config: &SourceConfig,
    previous: &[&LocatedHypothesis],
    deadline: Option<Instant>,
) -> Result<AssociationResult, SourceError> {
    if !previous.is_empty() && config.search_strategy != SearchStrategy::RevalidatePreviousFitsV1 {
        return Err(SourceError::InvalidConfig(
            "previous fits require an explicit search strategy",
        ));
    }
    associate_impl(observations, config, previous, deadline)
}

fn associate_impl(
    observations: &[Observation],
    config: &SourceConfig,
    previous: &[&LocatedHypothesis],
    deadline: Option<Instant>,
) -> Result<AssociationResult, SourceError> {
    config.validate()?;
    if deadline.is_some_and(|cut| Instant::now() >= cut) {
        return Err(SourceError::DeadlineExceeded);
    }
    if observations.len() > config.maximum_observations
        || previous.len() > config.maximum_hypotheses
        || previous
            .iter()
            .any(|fit| fit.observation_ids.len() > config.maximum_observations)
    {
        return Err(SourceError::CapacityExceeded);
    }
    let mut ids = BTreeSet::new();
    let mut available = Vec::new();
    let mut out_of_scope_ids = Vec::new();
    for observation in observations {
        if observation.id.is_empty()
            || observation.id.len() > 256
            || observation.station_id.is_empty()
            || observation.station_id.len() > 256
            || !ids.insert(&observation.id)
        {
            return Err(SourceError::InvalidObservation(
                "empty/overbound/duplicate identity",
            ));
        }
        GeoPoint::new(
            observation.receiver.latitude_deg(),
            observation.receiver.longitude_deg(),
            observation.receiver.depth_km(),
        )
        .map_err(|_| SourceError::InvalidObservation("receiver geometry"))?;
        if !(-5.0..=10.0).contains(&observation.receiver.depth_km())
            || !config.contains(&observation.receiver)
        {
            out_of_scope_ids.push(observation.id.clone());
        } else {
            available.push(observation);
        }
    }
    available.sort_by(|a, b| a.id.cmp(&b.id));
    out_of_scope_ids.sort();
    let mut result = AssociationResult {
        hypotheses: Vec::new(),
        unassigned_ids: Vec::new(),
        out_of_scope_ids,
        evaluations: 0,
    };
    let Some(anchor) = available.iter().map(|obs| obs.onset_utc).min() else {
        return Ok(result);
    };
    if available
        .iter()
        .any(|obs| obs.onset_utc.unix_nanos() - anchor.unix_nanos() > 3_600_000_000_000)
    {
        return Err(SourceError::TimeRange);
    }
    while result.hypotheses.len() < config.maximum_hypotheses
        && available.len() >= config.minimum_stations
    {
        let mut best: Option<RefinedCandidate> = None;
        for depth_km in std::iter::once(config.fixed_depth_km)
            .chain(config.additional_depths_km.iter().copied())
        {
            if let Some(fit) = fit_at_depth(
                depth_km,
                &available,
                anchor,
                config,
                &mut result.evaluations,
                deadline,
            )? && best
                .as_ref()
                .is_none_or(|old| better(&fit.candidate, &old.candidate))
            {
                best = Some(fit);
            }
        }
        for prior in previous {
            if let Some(fit) = revalidate_previous_fit(
                prior,
                &available,
                anchor,
                config,
                &mut result.evaluations,
                deadline,
            )? && best
                .as_ref()
                .is_none_or(|old| better(&fit.candidate, &old.candidate))
            {
                best = Some(fit);
            }
        }
        let Some(RefinedCandidate {
            candidate: best,
            steps: (lat_step, lon_step),
            ..
        }) = best
        else {
            break;
        };
        let selected: BTreeSet<_> = best.indices.iter().copied().collect();
        let origin_utc = origin_timestamp(anchor, best.origin_relative_s)?;
        let mut residual_seconds = Vec::new();
        for &index in &best.indices {
            let observation = available[index];
            residual_seconds.push((
                observation.id.clone(),
                relative_seconds(observation.onset_utc, anchor)
                    - best.origin_relative_s
                    - config.model.travel_time_s(
                        observation.phase,
                        &best.position,
                        &observation.receiver,
                    ),
            ));
        }
        residual_seconds.sort_by(|a, b| a.0.cmp(&b.0));
        let near_scope_boundary = (best.position.latitude_deg() - config.grid.min_latitude_deg())
            .min(config.grid.max_latitude_deg() - best.position.latitude_deg())
            < lat_step
            || (best.position.longitude_deg() - config.grid.min_longitude_deg())
                .min(config.grid.max_longitude_deg() - best.position.longitude_deg())
                < lon_step;
        let corner = GeoPoint::new(
            (best.position.latitude_deg() + lat_step).min(90.0),
            (best.position.longitude_deg() + lon_step).min(180.0),
            best.position.depth_km(),
        )
        .map_err(|_| SourceError::InvalidConfig("search scale"))?;
        result.hypotheses.push(LocatedHypothesis {
            hypocenter: best.position,
            origin_utc,
            observation_ids: residual_seconds.iter().map(|(id, _)| id.clone()).collect(),
            residual_seconds,
            distinct_stations: best.stations,
            rms_seconds: best.rms,
            azimuthal_gap_degrees: azimuthal_gap(&best.position, &available, &best.indices),
            near_scope_boundary,
            search_scale_km: great_circle_km(&best.position, &corner),
        });
        available = available
            .into_iter()
            .enumerate()
            .filter_map(|(i, obs)| (!selected.contains(&i)).then_some(obs))
            .collect();
    }
    result.unassigned_ids = available.iter().map(|obs| obs.id.clone()).collect();
    Ok(result)
}
