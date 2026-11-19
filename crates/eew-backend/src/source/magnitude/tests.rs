//! Authored consumer boundary tests; amplitudes are synthetic, not calibration.
use super::{Inputs, Request, RevisionCause, revision_cause};
use crate::{historical::HistoricalSession, station_motion::MagnitudeWaveformWindow};
use eew_core::{CanonicalZneVector, WoodAndersonFrame};
use eew_domain::{ContentHash, UtcTimestamp};
use eew_products::{geometry::GeoPoint, ground_motion_v2::StationMotionObservation};
use eew_source::{LocatedHypothesis, Observation};
use std::error::Error;

const ORIGIN: i64 = 1_484_006_400_000_000_000;

struct Fixture {
    descriptor: HistoricalSession,
    fit: LocatedHypothesis,
    observations: Vec<Observation>,
    windows: Vec<MagnitudeWaveformWindow>,
}

fn fixture() -> Result<Fixture, Box<dyn Error>> {
    let descriptor = serde_json::from_value(serde_json::json!({
        "schema_version":"eew.historical-session/6","session_id":"authored",
        "evidence_class":"synthetic_fault_injection","provider":"authored","endpoint":"authored",
        "start_unix_nanos":ORIGIN,"end_exclusive_unix_nanos":ORIGIN+120_000_000_000_i64,
        "channels":[],"files":[],"station_motion_development":{"local_magnitude_development":true}
    }))?;
    let mut observations = Vec::new();
    let mut windows = Vec::new();
    for (index, (lat, lon)) in [(34.5, -118.0), (34.0, -117.5)].into_iter().enumerate() {
        let receiver = GeoPoint::new(lat, lon, 0.0)?;
        let now = ORIGIN + 10_000_000_000;
        let unavailable = |unit: &str| serde_json::json!({"units":unit,"peaks":null,"unavailable_reason":"authored","valid_grid_start_utc":null,"valid_grid_end_exclusive_utc":null,"valid_sample_count":0,"method":"authored","conversion_delay_nanos":0,"conversion_history_samples":1,"coefficient_bits_sha256":null,"sigma_ln":null,"uncertainty_basis":null});
        let motion: StationMotionObservation = serde_json::from_value(serde_json::json!({
            "schema_version":"eew.product.station-observation/2","observation_id":format!("motion.{index}"),
            "station_id":format!("XF.TEST{index}.00"),"component_group":"HH","location":receiver,
            "waveform_provider":"authored","waveform_endpoint":"authored","evidence_class":"synthetic_fault_injection","causality":"causal",
            "session_start_utc":ORIGIN,"available_at_utc":now,"input_unit":"M/S","pga":unavailable("m/s^2"),"pgv":unavailable("m/s"),"inputs":[],
            "pipeline_identity":"authored","pipeline_configuration_sha256":"0".repeat(64),"sample_rate_hz":50,"passband_hz":[0.5,20.0],
            "core_signal_group_delay_nanos":0,"instrument_residual_delay_nanos":0,"source_clock_accuracy":"unknown","quality":"unknown","amplitude_recommendation":"downweight","clipped":null,"conversion_reset":null,
            "experimental":true,"warning_capability":false,"qualification":"Authored consumer boundary fixture"
        }))?;
        motion.validate()?;
        observations.push(Observation {
            id: format!("pick.{index}"),
            station_id: format!("XF.TEST{index}"),
            onset_utc: UtcTimestamp::from_unix_nanos(now)?,
            phase: eew_products::arrival::Phase::P,
            receiver,
        });
        windows.push(MagnitudeWaveformWindow {
            site_id: format!("XF.TEST{index}"),
            at_ns: 10_000_000_000,
            instrument_group: ContentHash::from_bytes([u8::try_from(index)?; 32]),
            motion,
            motion_revision: 1,
            motion_payload_sha256: ContentHash::from_bytes([1; 32]),
            waveform: WoodAndersonFrame {
                samples: vec![CanonicalZneVector {
                    z_up: 0.0,
                    north: 0.001,
                    east: 0.0001,
                }],
                output_start_utc: Some(UtcTimestamp::from_unix_nanos(now)?),
                output_end_exclusive_utc: Some(UtcTimestamp::from_unix_nanos(now + 20_000_000)?),
                input_unit: Some(eew_core::PhysicalUnit::MetresPerSecond),
                unavailable: None,
                reset: None,
                coefficient_bits_sha256: Some(ContentHash::from_hex(
                    eew_products::local_magnitude::VELOCITY_COEFFICIENT_SHA256,
                )?),
                output_values_sha256: ContentHash::from_bytes([2; 32]),
            },
        });
    }
    let fit = LocatedHypothesis {
        hypocenter: GeoPoint::new(34.0, -118.0, 10.0)?,
        origin_utc: UtcTimestamp::from_unix_nanos(ORIGIN)?,
        observation_ids: observations.iter().map(|o| o.id.clone()).collect(),
        residual_seconds: Vec::new(),
        distinct_stations: 2,
        rms_seconds: 0.0,
        azimuthal_gap_degrees: 0.0,
        near_scope_boundary: false,
        search_scale_km: 1.0,
    };
    Ok(Fixture {
        descriptor,
        fit,
        observations,
        windows,
    })
}

#[test]
fn revision_diagnostics_distinguish_actual_estimate_station_and_support_changes()
-> Result<(), Box<dyn Error>> {
    let Fixture {
        descriptor,
        fit,
        observations,
        windows,
    } = fixture()?;
    let estimate = |windows: &[MagnitudeWaveformWindow], at| {
        Inputs::new(windows).estimate(Request {
            timeline: super::Timeline::Historical(&descriptor),
            fit: &fit,
            observations: &observations,
            geometry_supported: true,
            velocity_p: 6.0,
            source_id: "source.authored",
            revision: 1,
            at,
        })
    };
    let baseline = estimate(&windows, 10_000_000_000)?;
    let mut higher = windows.clone();
    for window in &mut higher {
        window.waveform.samples[0].north *= 2.0;
        window.waveform.samples[0].east *= 2.0;
    }
    let changed = estimate(&higher, 10_000_000_000)?;
    assert_ne!(baseline.estimate, changed.estimate);
    assert_eq!(revision_cause(&baseline, &changed), RevisionCause::Estimate);

    let one_station = estimate(&windows[..1], 10_000_000_000)?;
    let higher_station = estimate(&higher[..1], 10_000_000_000)?;
    assert_eq!(one_station.estimate, higher_station.estimate);
    assert_eq!(
        one_station.unavailable_reason,
        higher_station.unavailable_reason
    );
    assert_ne!(one_station.stations, higher_station.stations);
    assert_eq!(
        revision_cause(&one_station, &higher_station),
        RevisionCause::StationResult
    );

    let mut more_support = windows.clone();
    for window in &windows {
        let mut next = window.clone();
        next.at_ns += 20_000_000;
        next.motion_revision += 1;
        let start = UtcTimestamp::from_unix_nanos(ORIGIN + 10_020_000_000)?;
        next.motion.available_at_utc = start;
        next.waveform.output_start_utc = Some(start);
        next.waveform.output_end_exclusive_utc =
            Some(UtcTimestamp::from_unix_nanos(ORIGIN + 10_040_000_000)?);
        next.waveform.samples[0].north *= 0.5;
        next.waveform.samples[0].east *= 0.5;
        more_support.push(next);
    }
    let supported = estimate(&more_support, 10_020_000_000)?;
    assert_eq!(baseline.estimate, supported.estimate);
    assert_ne!(baseline.stations[0].inputs, supported.stations[0].inputs);
    assert_eq!(supported.stations[0].valid_samples, 2);
    assert_eq!(
        revision_cause(&baseline, &supported),
        RevisionCause::OtherObservation
    );
    Ok(())
}

#[test]
fn magnitude_consumer_withholds_clipped_stale_zero_ambiguous_future_and_unaligned_inputs()
-> Result<(), Box<dyn Error>> {
    let Fixture {
        descriptor,
        fit,
        observations,
        windows,
    } = fixture()?;
    let estimate = |windows: &[MagnitudeWaveformWindow], at| {
        Inputs::new(windows).estimate(Request {
            timeline: super::Timeline::Historical(&descriptor),
            fit: &fit,
            observations: &observations,
            geometry_supported: true,
            velocity_p: 6.0,
            source_id: "source.authored",
            revision: 1,
            at,
        })
    };
    let baseline = estimate(&windows, 10_000_000_000)?;
    assert!(baseline.estimate.value().is_some());
    assert_eq!(baseline.total_sigma, None);
    let mut mixed_quality = windows.clone();
    for window in &mut mixed_quality {
        window.motion.clipped = Some(false);
    }
    let mut unknown = mixed_quality[0].clone();
    unknown.motion.clipped = None;
    unknown.at_ns += 20_000_000;
    unknown.motion_revision = 2;
    let next = UtcTimestamp::from_unix_nanos(ORIGIN + 10_020_000_000)?;
    unknown.motion.available_at_utc = next;
    unknown.waveform.output_start_utc = Some(next);
    unknown.waveform.output_end_exclusive_utc =
        Some(UtcTimestamp::from_unix_nanos(ORIGIN + 10_040_000_000)?);
    mixed_quality.push(unknown);
    let mixed = estimate(&mixed_quality, 10_020_000_000)?;
    assert!(mixed.estimate.value().is_some());
    assert_eq!(
        mixed.stations[0].clipped, None,
        "one unknown contributor must remain unknown"
    );
    assert_eq!(mixed.stations[1].clipped, Some(false));
    let mut contradictory = mixed.clone();
    contradictory.stations[0].clipped = Some(false);
    assert!(
        contradictory.validate().is_err(),
        "reader must reject a clean-clipping claim over unknown contributing input"
    );
    let stale = estimate(&windows, 40_000_000_000)?;
    assert!(stale.estimate.value().is_none());
    assert!(
        stale
            .stations
            .iter()
            .all(
                |s| s.unavailable_reason.as_deref() == Some("stale_waveform_input")
                    && s.inputs.len() == 1
            )
    );
    let mut clipped = windows.clone();
    for w in &mut clipped {
        w.motion.clipped = Some(true);
        w.motion.amplitude_recommendation = "exclude".to_owned();
        w.waveform.samples.clear();
        w.waveform.coefficient_bits_sha256 = None;
    }
    let refused = estimate(&clipped, 10_000_000_000)?;
    assert!(refused.estimate.value().is_none());
    assert!(refused.stations.iter().all(|s| s.clipped == Some(true)
        && s.unavailable_reason.as_deref() == Some("clipped_input")
        && !s.inputs.is_empty()));
    let mut zero = windows.clone();
    for w in &mut zero {
        w.waveform.samples[0].north = 0.0;
        w.waveform.samples[0].east = 0.0;
    }
    let refused = estimate(&zero, 10_000_000_000)?;
    assert!(refused.estimate.value().is_none());
    assert!(
        refused
            .stations
            .iter()
            .all(|s| s.north_peak_mm == Some(0.0) && s.station_ml.is_none())
    );
    let mut future = windows.clone();
    future[1].at_ns = 20_000_000_000;
    let prefix = estimate(&future, 10_000_000_000)?;
    assert!(prefix.estimate.value().is_none());
    assert_eq!(
        prefix
            .stations
            .iter()
            .filter(|s| s.station_ml.is_some())
            .count(),
        1
    );
    let mut ambiguous = windows.clone();
    let mut duplicate = windows[0].clone();
    duplicate.instrument_group = ContentHash::from_bytes([3; 32]);
    ambiguous.push(duplicate);
    let refused = estimate(&ambiguous, 10_000_000_000)?;
    assert!(refused.estimate.value().is_none());
    assert!(
        refused
            .stations
            .iter()
            .any(
                |s| s.unavailable_reason.as_deref() == Some("ambiguous_instrument_groups")
                    && s.instrument_group_sha256.is_none()
            )
    );
    let mut unaligned = windows.clone();
    for w in &mut unaligned {
        w.motion.instrument_residual_delay_nanos = None;
    }
    let refused = estimate(&unaligned, 10_000_000_000)?;
    assert!(refused.estimate.value().is_none());
    assert!(
        refused
            .stations
            .iter()
            .all(|s| s.unavailable_reason.as_deref() == Some("unknown_upstream_time_alignment"))
    );
    Ok(())
}

#[test]
fn regional_magnitude_respects_monotonic_freshness_and_scoped_retirement()
-> Result<(), Box<dyn Error>> {
    let Fixture {
        fit,
        observations,
        windows,
        ..
    } = fixture()?;
    let mut history = super::RegionalWaveforms::default();
    let clock = |relative_utc, monotonic| -> Result<eew_core::ClockReading, Box<dyn Error>> {
        Ok(eew_core::ClockReading {
            utc: eew_domain::ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(
                ORIGIN + relative_utc,
            )?),
            monotonic: eew_domain::MonotonicTimestamp::from_nanos(monotonic),
        })
    };
    let estimate = |history: &super::RegionalWaveforms, reading: eew_core::ClockReading| {
        history.inputs().estimate(Request {
            timeline: super::Timeline::Regional(reading),
            fit: &fit,
            observations: &observations,
            geometry_supported: true,
            velocity_p: 6.0,
            source_id: "source.regional",
            revision: 1,
            at: reading.monotonic.nanos(),
        })
    };
    let first = clock(10_000_000_000, 10_000_000_000)?;
    assert!(
        history
            .admit(windows.clone(), clock(10_000_000_000, 9_999_999_999)?)
            .is_err()
    );
    assert!(estimate(&history, first)?.estimate.value().is_none());
    history.admit(windows.clone(), first)?;
    let just_fresh = estimate(&history, clock(70_000_000_000, 39_999_999_999)?)?;
    assert!(just_fresh.estimate.value().is_some());
    let stale = estimate(&history, clock(11_000_000_000, 40_000_000_000)?)?;
    assert!(stale.estimate.value().is_none());
    assert!(
        stale.stations.iter().all(|station| {
            station.unavailable_reason.as_deref() == Some("stale_waveform_input")
        })
    );
    history.retire_group(windows[0].instrument_group);
    let remaining = estimate(&history, first)?;
    assert!(remaining.estimate.value().is_none());
    assert_eq!(
        remaining
            .stations
            .iter()
            .filter(|station| station.station_ml.is_some())
            .count(),
        1
    );
    history.retire_station(&windows[1].site_id);
    assert!(
        estimate(&history, first)?
            .stations
            .iter()
            .all(|station| station.inputs.is_empty())
    );
    Ok(())
}
