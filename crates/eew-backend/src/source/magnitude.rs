//! Waveform-conditioned development ML through the existing source authority.
use super::{error, utc_at};
use crate::{BackendError, historical::HistoricalSession, station_motion::MagnitudeWaveformWindow};
use eew_core::ClockReading;
use eew_domain::{ContentHash, UtcTimestamp};
use eew_products::{
    geometry::slant_distance_km,
    local_magnitude::{
        LOCAL_MAGNITUDE_COEFFICIENT_SHA256, LOCAL_MAGNITUDE_ID, LOCAL_MAGNITUDE_SCALE,
        LocalMagnitudeStation, MAGNITUDE_WINDOW_NANOS, MINIMUM_MAGNITUDE_STATIONS,
        MagnitudeWaveformReference, QUALIFICATION, SOURCE_MAGNITUDE_SCHEMA,
        SourceMagnitudeObservation, WAVEFORM_MODEL_ID, WAVEFORM_MODEL_SHA256,
        component_local_magnitude, local_magnitude_request_scope, mean_components, median_stations,
    },
    source::MagnitudeEstimate,
};
use eew_source::{LocatedHypothesis, Observation};
use std::collections::BTreeMap;

#[cfg(test)]
mod tests;

const MAXIMUM_WORK: u64 = 50_000_000;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum RevisionCause {
    Estimate,
    StationResult,
    OtherObservation,
}

/// Diagnose an already-detected change; this does not select revisions.
/// Categories are exclusive, with aggregate changes taking precedence over
/// station results, then remaining support/provenance/observation changes.
pub(super) fn revision_cause(
    old: &SourceMagnitudeObservation,
    new: &SourceMagnitudeObservation,
) -> RevisionCause {
    if old.estimate != new.estimate
        || old.total_sigma != new.total_sigma
        || old.unavailable_reason != new.unavailable_reason
    {
        RevisionCause::Estimate
    } else if old.source_hypocenter != new.source_hypocenter
        || old.first_assigned_p_onset_unix_nanos != new.first_assigned_p_onset_unix_nanos
        || old.stations.len() != new.stations.len()
        || old.stations.iter().zip(&new.stations).any(|(a, b)| {
            a.station_id != b.station_id
                || a.instrument_group_sha256 != b.instrument_group_sha256
                || a.receiver != b.receiver
                || a.hypocentral_distance_km != b.hypocentral_distance_km
                || a.conditional_p_unix_nanos != b.conditional_p_unix_nanos
                || a.north_peak_mm != b.north_peak_mm
                || a.east_peak_mm != b.east_peak_mm
                || a.north_ml != b.north_ml
                || a.east_ml != b.east_ml
                || a.station_ml != b.station_ml
                || a.clipped != b.clipped
                || a.unavailable_reason != b.unavailable_reason
        })
    {
        RevisionCause::StationResult
    } else {
        RevisionCause::OtherObservation
    }
}

pub(super) fn enabled(descriptor: &HistoricalSession) -> bool {
    descriptor
        .station_motion_development
        .as_ref()
        .is_some_and(|c| c.local_magnitude_development)
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "finite bounded model travel rounded to whole nanoseconds"
)]
fn travel_nanos(seconds: f64) -> Result<i64, BackendError> {
    let nanos = (seconds * 1_000_000_000.0).round();
    if !nanos.is_finite() || !(0.0..=86_400_000_000_000.0).contains(&nanos) {
        return Err(error("magnitude conditioning travel outside bound"));
    }
    Ok(nanos as i64)
}

fn work(counter: &mut u64) -> Result<(), BackendError> {
    *counter = counter
        .checked_add(1)
        .ok_or_else(|| error("magnitude work overflow"))?;
    if *counter > MAXIMUM_WORK {
        return Err(error("magnitude work capacity exceeded; no prefix adopted"));
    }
    Ok(())
}

#[derive(Clone, Copy)]
pub(super) enum Timeline<'a> {
    Historical(&'a HistoricalSession),
    Regional(ClockReading),
}

pub(super) struct Request<'a> {
    pub timeline: Timeline<'a>,
    pub fit: &'a LocatedHypothesis,
    pub observations: &'a [Observation],
    pub geometry_supported: bool,
    pub velocity_p: f64,
    pub source_id: &'a str,
    pub revision: u32,
    pub at: u64,
}

pub(super) fn estimate(
    historical: Option<&mut Inputs<'_>>,
    regional: Option<&mut Inputs<'_>>,
    request: Request<'_>,
) -> Result<SourceMagnitudeObservation, BackendError> {
    if let Some(history) = historical {
        history.estimate(request)
    } else {
        regional
            .ok_or_else(|| error("magnitude waveform input ownership is absent"))?
            .estimate(request)
    }
}

pub(super) struct Inputs<'a> {
    groups: BTreeMap<(String, ContentHash), Vec<&'a MagnitudeWaveformWindow>>,
    pub work: u64,
}

impl<'a> Inputs<'a> {
    pub fn new(windows: &'a [MagnitudeWaveformWindow]) -> Self {
        let mut groups: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for window in windows {
            groups
                .entry((window.site_id.clone(), window.instrument_group))
                .or_default()
                .push(window);
        }
        for windows in groups.values_mut() {
            windows.sort_by_key(|w| w.at_ns);
        }
        Self { groups, work: 0 }
    }

    pub fn estimate(
        &mut self,
        request: Request<'_>,
    ) -> Result<SourceMagnitudeObservation, BackendError> {
        let Request {
            timeline,
            fit,
            observations,
            geometry_supported,
            velocity_p,
            source_id,
            revision,
            at,
        } = request;
        let available = match timeline {
            Timeline::Historical(descriptor) => utc_at(
                UtcTimestamp::from_unix_nanos(descriptor.start_unix_nanos).map_err(error)?,
                at,
            )?,
            Timeline::Regional(reading) => reading.utc.utc(),
        }
        .unix_nanos();
        let mut result = SourceMagnitudeObservation {
            schema_version: SOURCE_MAGNITUDE_SCHEMA.to_owned(),
            product_id: format!("{source_id}.magnitude"),
            source_product_id: source_id.to_owned(),
            source_revision: revision,
            available_at_unix_nanos: available,
            model_id: LOCAL_MAGNITUDE_ID.to_owned(),
            model_coefficient_bits_sha256: LOCAL_MAGNITUDE_COEFFICIENT_SHA256.to_owned(),
            waveform_model_id: WAVEFORM_MODEL_ID.to_owned(),
            waveform_model_sha256: WAVEFORM_MODEL_SHA256.to_owned(),
            source_hypocenter: geometry_supported.then_some(fit.hypocenter),
            stations: Vec::new(),
            minimum_stations: MINIMUM_MAGNITUDE_STATIONS,
            estimate: MagnitudeEstimate::Unavailable,
            total_sigma: None,
            first_assigned_p_onset_unix_nanos: observations
                .iter()
                .filter(|o| {
                    fit.observation_ids.contains(&o.id)
                        && o.phase == eew_products::arrival::Phase::P
                })
                .map(|o| o.onset_utc.unix_nanos())
                .min(),
            unavailable_reason: Some("insufficient_supported_station_amplitudes".to_owned()),
            qualification: QUALIFICATION.to_owned(),
            experimental: true,
            warning_capability: false,
        };
        if !geometry_supported || !local_magnitude_request_scope(&fit.hypocenter) {
            result.unavailable_reason =
                Some("source_geometry_or_request_scope_unsupported".to_owned());
            result.validate().map_err(error)?;
            return Ok(result);
        }
        let expiry = match timeline {
            Timeline::Historical(descriptor) => {
                descriptor
                    .station_motion_development
                    .as_ref()
                    .ok_or_else(|| error("magnitude missing waveform configuration"))?
                    .expiry_nanos
            }
            Timeline::Regional(_) => REGIONAL_WAVEFORM_FRESHNESS_NANOS,
        };
        let mut stations = BTreeMap::new();
        for observation in observations
            .iter()
            .filter(|o| fit.observation_ids.contains(&o.id))
        {
            stations
                .entry(observation.station_id.clone())
                .or_insert(observation.receiver);
        }
        for (station_id, receiver) in stations {
            let distance = slant_distance_km(&fit.hypocenter, &receiver);
            let conditional_p = fit
                .origin_utc
                .unix_nanos()
                .checked_add(travel_nanos(distance / velocity_p)?)
                .ok_or_else(|| error("magnitude conditioning time overflow"))?;
            // The continuously observed filter history may precede P. Its
            // output peaks are conditioned on the declared post-P window;
            // full valid history was already enforced by the waveform owner.
            let begin = conditional_p;
            let end = conditional_p
                .checked_add(MAGNITUDE_WINDOW_NANOS)
                .ok_or_else(|| error("magnitude window overflow"))?;
            // Only groups already available may affect a prefix or ambiguity.
            let matching: Vec<_> = self
                .groups
                .iter()
                .filter(|((s, _), ws)| {
                    s == &station_id && ws.first().is_some_and(|w| w.at_ns <= at)
                })
                .collect();
            let mut station = LocalMagnitudeStation {
                station_id,
                instrument_group_sha256: None,
                receiver,
                hypocentral_distance_km: distance,
                conditional_p_unix_nanos: conditional_p,
                signal_start_unix_nanos: None,
                signal_end_exclusive_unix_nanos: None,
                north_peak_mm: None,
                east_peak_mm: None,
                north_ml: None,
                east_ml: None,
                station_ml: None,
                valid_samples: 0,
                clipped: None,
                unavailable_reason: Some("waveform_input_unavailable".to_owned()),
                inputs: Vec::new(),
            };
            if matching.len() != 1 {
                if matching.len() > 1 {
                    station.unavailable_reason = Some("ambiguous_instrument_groups".to_owned());
                }
                result.stations.push(station);
                continue;
            }
            let ((_, group), windows) = matching[0];
            station.instrument_group_sha256 = Some(group.to_hex());
            let prefix = &windows[..windows.partition_point(|w| w.at_ns <= at)];
            let latest = prefix
                .last()
                .ok_or_else(|| error("magnitude prefix unavailable"))?;
            let stale = match timeline {
                Timeline::Historical(_) => {
                    available.saturating_sub(latest.motion.available_at_utc.unix_nanos()) >= expiry
                }
                Timeline::Regional(_) => at.saturating_sub(latest.at_ns) >= expiry.unsigned_abs(),
            };
            if stale {
                station.unavailable_reason = Some("stale_waveform_input".to_owned());
                station.clipped = latest.motion.clipped;
                station.inputs.push(reference(latest));
                result.stations.push(station);
                continue;
            }
            if prefix.iter().any(|w| {
                w.motion.clipped == Some(true)
                    && w.motion.available_at_utc.unix_nanos() >= conditional_p
            }) {
                station.clipped = Some(true);
            }
            if station.clipped == Some(true) {
                for window in prefix.iter().filter(|w| {
                    w.motion.clipped == Some(true)
                        && w.motion.available_at_utc.unix_nanos() >= conditional_p
                }) {
                    station.inputs.push(reference(window));
                }
            }
            let reset = prefix
                .iter()
                .rposition(|w| w.waveform.reset.is_some())
                .unwrap_or(0);
            let mut north = 0.0_f64;
            let mut east = 0.0_f64;
            let mut all_clipping_known = true;
            for window in &prefix[reset..] {
                work(&mut self.work)?;
                if window.motion.clipped == Some(true) {
                    station.clipped = Some(true);
                    if !station.inputs.iter().any(|r| {
                        r.motion_product_id == window.motion.observation_id
                            && r.motion_revision == window.motion_revision
                    }) {
                        station.inputs.push(reference(window));
                    }
                    continue;
                }
                let Some(position) = window.motion.location else {
                    continue;
                };
                if slant_distance_km(&position, &receiver) > 1e-6 {
                    station.unavailable_reason =
                        Some("station_metadata_position_mismatch".to_owned());
                    continue;
                }
                let Some(start) = window.waveform.output_start_utc else {
                    continue;
                };
                let Some(delay) = window
                    .motion
                    .core_signal_group_delay_nanos
                    .and_then(|d| i64::try_from(d).ok())
                    .zip(window.motion.instrument_residual_delay_nanos)
                    .and_then(|(a, b)| a.checked_add(b))
                else {
                    station.unavailable_reason = Some("unknown_upstream_time_alignment".to_owned());
                    continue;
                };
                let start = start
                    .unix_nanos()
                    .checked_sub(delay)
                    .ok_or_else(|| error("magnitude signal time overflow"))?;
                let mut used = false;
                for (i, value) in window.waveform.samples.iter().enumerate() {
                    work(&mut self.work)?;
                    let time = start
                        .checked_add(
                            i64::try_from(i)
                                .map_err(error)?
                                .checked_mul(20_000_000)
                                .ok_or_else(|| error("magnitude sample time overflow"))?,
                        )
                        .ok_or_else(|| error("magnitude sample time overflow"))?;
                    if time < begin || time >= end {
                        continue;
                    }
                    north = north.max(value.north.abs());
                    east = east.max(value.east.abs());
                    station.valid_samples += 1;
                    let _first = station.signal_start_unix_nanos.get_or_insert(time);
                    station.signal_end_exclusive_unix_nanos = Some(
                        time.checked_add(20_000_000)
                            .ok_or_else(|| error("magnitude end time overflow"))?,
                    );
                    used = true;
                }
                if used {
                    all_clipping_known &= window.motion.clipped == Some(false);
                    station.inputs.push(reference(window));
                }
            }
            if station.inputs.is_empty() {
                station.inputs.push(reference(latest));
            }
            if station.valid_samples > 0 {
                station.north_peak_mm = Some(north * 1000.0);
                station.east_peak_mm = Some(east * 1000.0);
                if station.clipped != Some(true) {
                    station.clipped = all_clipping_known.then_some(false);
                }
            }
            if station.clipped == Some(true) {
                station.unavailable_reason = Some("clipped_input".to_owned());
            } else if !(10.0..=700.0).contains(&distance) {
                station.unavailable_reason = Some("outside_relation_distance".to_owned());
            } else if station.valid_samples > 0 {
                station.north_ml = station
                    .north_peak_mm
                    .filter(|v| *v > 0.0)
                    .map(|v| component_local_magnitude(v, distance))
                    .transpose()
                    .map_err(error)?;
                station.east_ml = station
                    .east_peak_mm
                    .filter(|v| *v > 0.0)
                    .map(|v| component_local_magnitude(v, distance))
                    .transpose()
                    .map_err(error)?;
                station.station_ml = mean_components(station.north_ml, station.east_ml);
                station.unavailable_reason = station
                    .station_ml
                    .is_none()
                    .then(|| "non_positive_horizontal_amplitudes".to_owned());
            }
            result.stations.push(station);
        }
        if let Some(value) = median_stations(&result.stations, MINIMUM_MAGNITUDE_STATIONS) {
            result.estimate = MagnitudeEstimate::ProvisionalUncalibrated {
                value,
                scale: LOCAL_MAGNITUDE_SCALE.to_owned(),
                uncertainty: None,
            };
            result.unavailable_reason = None;
        }
        result.validate().map_err(error)?;
        Ok(result)
    }
}

// Retain the full post-P window plus the bounded station-motion freshness lease.
const REGIONAL_WAVEFORM_FRESHNESS_NANOS: i64 = 30_000_000_000;
const REGIONAL_WAVEFORM_HISTORY_NANOS: u64 = 90_000_000_000;
const MAX_REGIONAL_WAVEFORM_WINDOWS: usize = 8192;

#[derive(Default)]
pub(super) struct RegionalWaveforms {
    windows: Vec<MagnitudeWaveformWindow>,
}

impl RegionalWaveforms {
    pub(super) fn admit(
        &mut self,
        windows: Vec<MagnitudeWaveformWindow>,
        now: ClockReading,
    ) -> Result<(), BackendError> {
        let now_ns = now.monotonic.nanos();
        if windows
            .iter()
            .any(|window| window.at_ns > now_ns || window.motion.available_at_utc > now.utc.utc())
        {
            return Err(error(
                "regional magnitude waveform availability is ahead of source clock",
            ));
        }
        let fresh = |window: &MagnitudeWaveformWindow| {
            now_ns.saturating_sub(window.at_ns) < REGIONAL_WAVEFORM_HISTORY_NANOS
        };
        let keep = self.windows.iter().filter(|window| fresh(window)).count();
        let added = windows.iter().filter(|window| fresh(window)).count();
        if keep.saturating_add(added) > MAX_REGIONAL_WAVEFORM_WINDOWS {
            return Err(BackendError::DevelopmentSourceCapacity {
                reason: "regional magnitude waveform capacity".to_owned(),
            });
        }
        self.windows.retain(fresh);
        self.windows.extend(windows.into_iter().filter(fresh));
        Ok(())
    }

    pub(super) fn retire_group(&mut self, group: ContentHash) {
        self.windows
            .retain(|window| window.instrument_group != group);
    }

    pub(super) fn retire_station(&mut self, site: &str) {
        self.windows.retain(|window| window.site_id != site);
    }

    pub(super) fn clear(&mut self) {
        self.windows.clear();
    }

    pub(super) fn inputs(&self) -> Inputs<'_> {
        Inputs::new(&self.windows)
    }
}

fn reference(window: &MagnitudeWaveformWindow) -> MagnitudeWaveformReference {
    MagnitudeWaveformReference {
        motion: window.motion.clone(),
        motion_product_id: window.motion.observation_id.clone(),
        motion_revision: window.motion_revision,
        motion_payload_sha256: window.motion_payload_sha256.to_hex(),
        waveform_values_sha256: window.waveform.output_values_sha256.to_hex(),
        coefficient_bits_sha256: window.waveform.coefficient_bits_sha256.map(|h| h.to_hex()),
        available_at_unix_nanos: window.motion.available_at_utc.unix_nanos(),
    }
}
