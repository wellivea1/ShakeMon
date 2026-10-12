//! Authored forward/inverse cases; no regional accuracy or calibrated coverage.
use eew_domain::UtcTimestamp;
use eew_products::{
    arrival::{Phase, VelocityModel},
    geometry::{GeoPoint, great_circle_km},
    grid::Grid,
};
use eew_source::{Observation, SourceConfig, SourceError, associate};
use std::{collections::BTreeSet, error::Error};

fn config() -> Result<SourceConfig, Box<dyn Error>> {
    Ok(SourceConfig {
        model: VelocityModel::new("uncalibrated-authored-constant/1", 6.0, 3.5, 0.1)?,
        grid: Grid::new("authored-region", 34.5, 35.5, -118.5, -117.5, 51, 51)?,
        fixed_depth_km: 10.0,
        residual_tolerance_s: 0.3,
        minimum_stations: 4,
        maximum_hypotheses: 4,
        maximum_observations: 64,
        maximum_distance_km: 200.0,
        refinement_rounds: 4,
        maximum_evaluations: 2_000_000,
    })
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "authored finite travel durations under one minute, rounded to nanoseconds"
)]
fn observations(
    config: &SourceConfig,
    source: GeoPoint,
    origin: i64,
    label: &str,
) -> Result<Vec<Observation>, Box<dyn Error>> {
    let mut result = Vec::new();
    for (index, (lat, lon)) in [
        (34.7, -118.0),
        (35.3, -118.0),
        (35.0, -118.3),
        (35.0, -117.7),
        (34.8, -118.2),
        (35.2, -117.8),
    ]
    .into_iter()
    .enumerate()
    {
        let receiver = GeoPoint::new(lat, lon, -0.1)?;
        for phase in [Phase::P, Phase::S] {
            let travel = config.model.travel_time_s(phase, &source, &receiver);
            result.push(Observation {
                id: format!("{label}-{index}-{}", phase.label()),
                station_id: format!("CI.STA{index}"),
                onset_utc: UtcTimestamp::from_unix_nanos(
                    origin + (travel * 1_000_000_000.0).round() as i64,
                )?,
                phase,
                receiver,
            });
        }
    }
    Ok(result)
}

const ORIGIN: i64 = 1_600_000_000_000_000_000;

#[test]
fn live_source_deadline_preserves_the_operator_and_refuses_without_partial_result()
-> Result<(), Box<dyn Error>> {
    let config = config()?;
    let data = observations(
        &config,
        GeoPoint::new(35.013, -118.027, 10.0)?,
        ORIGIN,
        "deadline",
    )?;
    assert_eq!(
        associate(&data, &config)?,
        eew_source::associate_with_deadline(
            &data,
            &config,
            std::time::Instant::now() + std::time::Duration::from_secs(30)
        )?
    );
    assert_eq!(
        eew_source::associate_with_deadline(&data, &config, std::time::Instant::now()),
        Err(SourceError::DeadlineExceeded)
    );
    Ok(())
}

#[test]
fn fit_derives_origin_and_location_and_is_permutation_invariant() -> Result<(), Box<dyn Error>> {
    let config = config()?;
    let point = GeoPoint::new(35.013, -118.027, 10.0)?;
    let mut observations = observations(&config, point, ORIGIN, "a")?;
    let result = associate(&observations, &config)?;
    assert_eq!(result.hypotheses.len(), 1);
    let fit = &result.hypotheses[0];
    assert!(great_circle_km(&fit.hypocenter, &point) < 0.1);
    assert!((fit.origin_utc.unix_nanos() - ORIGIN).abs() < 10_000_000);
    assert!(fit.rms_seconds < 0.01);
    assert!(fit.azimuthal_gap_degrees < 180.0);
    assert_eq!(fit.distinct_stations, 6);
    assert_eq!(fit.observation_ids.len(), 12);
    observations.reverse();
    assert_eq!(associate(&observations, &config)?, result);
    Ok(())
}

#[test]
fn concurrent_events_are_separate_and_never_share_observations() -> Result<(), Box<dyn Error>> {
    let config = config()?;
    let first = GeoPoint::new(34.91, -118.12, 10.0)?;
    let second = GeoPoint::new(35.12, -117.88, 10.0)?;
    let mut data = observations(&config, first, ORIGIN, "a")?;
    data.extend(observations(&config, second, ORIGIN + 2_000_000_000, "b")?);
    let result = associate(&data, &config)?;
    assert_eq!(result.hypotheses.len(), 2);
    let assigned: Vec<_> = result
        .hypotheses
        .iter()
        .flat_map(|hyp| hyp.observation_ids.iter())
        .collect();
    assert_eq!(
        assigned.len(),
        assigned.iter().copied().collect::<BTreeSet<_>>().len()
    );
    for (point, origin) in [(first, ORIGIN), (second, ORIGIN + 2_000_000_000)] {
        assert!(
            result
                .hypotheses
                .iter()
                .any(|hyp| great_circle_km(&hyp.hypocenter, &point) < 0.2
                    && (hyp.origin_utc.unix_nanos() - origin).abs() < 20_000_000)
        );
    }
    Ok(())
}

#[test]
fn duplicate_channels_do_not_supply_distinct_station_support() -> Result<(), Box<dyn Error>> {
    let config = config()?;
    let mut data = observations(&config, GeoPoint::new(35.0, -118.0, 10.0)?, ORIGIN, "a")?;
    for observation in &mut data {
        observation.station_id = "CI.ONE".to_owned();
    }
    let result = associate(&data, &config)?;
    assert!(result.hypotheses.is_empty());
    assert_eq!(result.unassigned_ids.len(), data.len());
    let duplicate = data[0].clone();
    data.push(duplicate);
    assert!(matches!(
        associate(&data, &config),
        Err(SourceError::InvalidObservation(_))
    ));
    Ok(())
}

#[test]
fn limits_bad_geometry_and_outside_scope_are_explicit() -> Result<(), Box<dyn Error>> {
    let mut config = config()?;
    let mut data = observations(&config, GeoPoint::new(35.0, -118.0, 10.0)?, ORIGIN, "a")?;
    data[0].receiver = GeoPoint::new(0.0, 0.0, 0.0)?;
    let result = associate(&data, &config)?;
    assert_eq!(result.out_of_scope_ids, vec![data[0].id.clone()]);
    config.maximum_evaluations = 1;
    assert_eq!(
        associate(&data, &config),
        Err(SourceError::CapacityExceeded)
    );
    config.fixed_depth_km = f64::NAN;
    assert!(matches!(
        associate(&data, &config),
        Err(SourceError::InvalidConfig(_))
    ));
    config.fixed_depth_km = 10.0;
    config.maximum_observations = 4;
    assert_eq!(
        associate(&data, &config),
        Err(SourceError::CapacityExceeded)
    );
    Ok(())
}

#[test]
#[expect(
    clippy::cast_possible_truncation,
    reason = "finite frozen reference offsets below one minute rounded to nanoseconds"
)]
fn inverse_fit_recovers_the_frozen_independent_python_point_source() -> Result<(), Box<dyn Error>> {
    let vector: serde_json::Value = serde_json::from_str(include_str!(
        "../../../tests/fixtures/eew-reference-vector/v1/scenario.json"
    ))?;
    let field = vector["arrival_fields"]
        .as_array()
        .ok_or("arrival fields")?
        .iter()
        .find(|field| field["source_representation"] == "point_source" && field["phase"] == "P")
        .ok_or("point P field")?;
    let grid: Grid = serde_json::from_value(field["grid"].clone())?;
    let model: VelocityModel = serde_json::from_value(vector["velocity_model"].clone())?;
    let expected: GeoPoint =
        serde_json::from_value(vector["source_revisions"][0]["hypocenter"].clone())?;
    let mut config = config()?;
    config.grid = grid;
    config.model = model;
    config.fixed_depth_km = expected.depth_km();
    let centers = config.grid.cell_centers()?;
    let mut data = Vec::new();
    for (station, index) in [0_usize, 23, 552, 575, 264, 287, 5, 570]
        .into_iter()
        .enumerate()
    {
        let travel = field["nominal_s"][index]
            .as_f64()
            .ok_or("reference onset")?;
        data.push(Observation {
            id: format!("python-reference-{index}"),
            station_id: format!("AUTHORED.S{station}"),
            onset_utc: UtcTimestamp::from_unix_nanos(
                ORIGIN + (travel * 1_000_000_000.0).round() as i64,
            )?,
            phase: Phase::P,
            receiver: centers[index],
        });
    }
    let result = associate(&data, &config)?;
    assert_eq!(result.hypotheses.len(), 1);
    assert_eq!(result.hypotheses[0].observation_ids.len(), data.len());
    assert!(great_circle_km(&result.hypotheses[0].hypocenter, &expected) < 0.1);
    assert!(
        (result.hypotheses[0].origin_utc.unix_nanos() - ORIGIN).abs() < 10_000_000,
        "fit {:?}, expected {:?}",
        result.hypotheses[0],
        expected
    );
    Ok(())
}
