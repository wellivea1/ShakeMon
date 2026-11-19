//! Authored forward/inverse cases; no regional accuracy or calibrated coverage.
use eew_domain::UtcTimestamp;
use eew_products::{
    arrival::{Phase, VelocityModel},
    geometry::{GeoPoint, great_circle_km},
    grid::Grid,
};
use eew_source::{
    Observation, SearchStrategy, SourceConfig, SourceError, associate, associate_with_previous,
};
use std::{collections::BTreeSet, error::Error};

fn config() -> Result<SourceConfig, Box<dyn Error>> {
    Ok(SourceConfig {
        model: VelocityModel::new("uncalibrated-authored-constant/1", 6.0, 3.5, 0.1)?,
        grid: Grid::new("authored-region", 34.5, 35.5, -118.5, -117.5, 51, 51)?,
        fixed_depth_km: 10.0,
        additional_depths_km: Vec::new(),
        residual_tolerance_s: 0.3,
        minimum_stations: 4,
        maximum_hypotheses: 4,
        maximum_observations: 64,
        maximum_distance_km: 200.0,
        refinement_rounds: 4,
        maximum_evaluations: 2_000_000,
        search_strategy: SearchStrategy::CoarseConsensusV1,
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
fn legacy_profile_preserves_serialization_and_original_fit() -> Result<(), Box<dyn Error>> {
    let config = config()?;
    let json = serde_json::to_string(&config)?;
    assert_eq!(
        json,
        concat!(
            r#"{"model":{"model_id":"uncalibrated-authored-constant/1","p_velocity_km_s":6.0,"s_velocity_km_s":3.5,"fractional_uncertainty":0.1},"#,
            r#""grid":{"grid_id":"authored-region","crs":"EPSG:4326","min_latitude_deg":34.5,"max_latitude_deg":35.5,"min_longitude_deg":-118.5,"max_longitude_deg":-117.5,"rows":51,"columns":51},"#,
            r#""fixed_depth_km":10.0,"residual_tolerance_s":0.3,"minimum_stations":4,"maximum_hypotheses":4,"maximum_observations":64,"maximum_distance_km":200.0,"refinement_rounds":4,"maximum_evaluations":2000000}"#,
        )
    );
    assert!(!json.contains("search_strategy"));
    let omitted: SourceConfig = serde_json::from_str(&json)?;
    assert_eq!(omitted, config);
    let mut value: serde_json::Value = serde_json::from_str(&json)?;
    value["search_strategy"] = "coarse_consensus_v1".into();
    let explicit: SourceConfig = serde_json::from_value(value.clone())?;
    assert_eq!(serde_json::to_string(&explicit)?, json);
    value["search_strategy"] = "unknown_strategy".into();
    assert!(serde_json::from_value::<SourceConfig>(value).is_err());
    let data = observations(&config, GeoPoint::new(35.013, -118.027, 10.0)?, ORIGIN, "a")?;
    let result = associate(&data, &omitted)?;
    assert_eq!(result, associate(&data, &explicit)?);
    let fit = &result.hypotheses[0];
    assert!(great_circle_km(&fit.hypocenter, &GeoPoint::new(35.013, -118.027, 10.0)?) < 0.1);
    assert!((fit.origin_utc.unix_nanos() - ORIGIN).abs() < 10_000_000);
    assert!(fit.rms_seconds < 0.01);
    assert_eq!(result.evaluations, 37_020);
    // Captured on Windows x86_64 MSVC before changing the algorithm. Platform
    // transcendental bits are not a portable geodesy contract; other targets
    // retain the equality and reference-tolerance checks above.
    #[cfg(all(target_os = "windows", target_arch = "x86_64", target_env = "msvc"))]
    assert_eq!(
        (
            fit.hypocenter.latitude_deg().to_bits(),
            fit.hypocenter.longitude_deg().to_bits(),
            fit.origin_utc.unix_nanos(),
            fit.rms_seconds.to_bits(),
            fit.search_scale_km.to_bits(),
            fit.azimuthal_gap_degrees.to_bits(),
            result.evaluations
        ),
        (
            4_630_124_460_123_378_069,
            13_861_377_865_216_064_302,
            1_599_999_999_999_997_800,
            4_550_730_419_056_818_135,
            4_569_248_021_712_577_826,
            4_636_571_274_504_783_932,
            37_020
        )
    );
    Ok(())
}

#[test]
fn opt_in_refinement_reaches_a_source_without_coarse_consensus() -> Result<(), Box<dyn Error>> {
    let mut config = config()?;
    config.grid = Grid::new("authored-region", 34.5, 35.5, -118.5, -117.5, 2, 2)?;
    let point = GeoPoint::new(35.0, -118.0, 10.0)?;
    let data: Vec<_> = observations(&config, point, ORIGIN, "off-grid")?
        .into_iter()
        .filter(|observation| observation.phase == Phase::P)
        .take(4)
        .collect();
    let legacy = associate(&data, &config)?;
    assert!(legacy.hypotheses.is_empty());
    assert_eq!(legacy.evaluations, 16);
    assert_eq!(legacy.unassigned_ids.len(), 4);

    config.search_strategy = SearchStrategy::RefineSeedBeamV1;
    let result = associate(&data, &config)?;
    assert_eq!(result.hypotheses.len(), 1);
    let fit = &result.hypotheses[0];
    assert_eq!(fit.distinct_stations, 4);
    assert_eq!(fit.observation_ids.len(), 4);
    assert!(great_circle_km(&fit.hypocenter, &point) < 0.1);
    assert!(
        fit.residual_seconds
            .iter()
            .all(|(_, residual)| residual.abs() <= config.residual_tolerance_s)
    );
    assert!(result.evaluations > legacy.evaluations);
    assert!(result.evaluations <= config.maximum_evaluations);
    let mut reversed = data.clone();
    reversed.reverse();
    assert_eq!(associate(&reversed, &config)?, result);
    assert_eq!(
        eew_source::associate_with_deadline(
            &data,
            &config,
            std::time::Instant::now() + std::time::Duration::from_secs(30)
        )?,
        result
    );
    Ok(())
}

fn off_grid_case() -> Result<(SourceConfig, Vec<Observation>), Box<dyn Error>> {
    let mut config = config()?;
    config.grid = Grid::new("authored-region", 34.5, 35.5, -118.5, -117.5, 2, 2)?;
    config.search_strategy = SearchStrategy::RefineSeedBeamV1;
    let data = observations(
        &config,
        GeoPoint::new(35.0, -118.0, 10.0)?,
        ORIGIN,
        "off-grid",
    )?
    .into_iter()
    .filter(|observation| observation.phase == Phase::P)
    .take(4)
    .collect();
    Ok((config, data))
}

#[test]
fn previous_fit_is_recomputed_with_current_support_and_shared_limits() -> Result<(), Box<dyn Error>>
{
    let (mut config, mut inputs) = off_grid_case()?;
    let first = associate(&inputs, &config)?;
    let previous = &first.hypotheses[0];
    assert!(matches!(
        associate_with_previous(&inputs, &config, &[previous], None),
        Err(SourceError::InvalidConfig(_))
    ));
    config.search_strategy = SearchStrategy::RevalidatePreviousFitsV1;
    // Isolate evaluation at the previous location from another local grid search.
    config.refinement_rounds = 0;
    assert!(associate(&inputs, &config)?.hypotheses.is_empty());
    let extra = observations(
        &config,
        GeoPoint::new(35.0, -118.0, 10.0)?,
        ORIGIN,
        "off-grid",
    )?
    .into_iter()
    .find(|observation| {
        observation.station_id == inputs[0].station_id && observation.phase == Phase::S
    })
    .ok_or("authored phase on the same station")?;
    inputs.push(extra);
    let result = associate_with_previous(&inputs, &config, &[previous], None)?;
    assert_eq!(result.hypotheses.len(), 1);
    assert_eq!(result.hypotheses[0].hypocenter, previous.hypocenter);
    assert_eq!(result.hypotheses[0].observation_ids.len(), 5);
    assert_eq!(result.hypotheses[0].distinct_stations, 4);
    assert_eq!(
        result.evaluations,
        associate(&inputs, &config)?.evaluations + 5
    );

    let mut capped = config.clone();
    capped.maximum_evaluations = result.evaluations - 1;
    assert_eq!(
        associate_with_previous(&inputs, &capped, &[previous], None),
        Err(SourceError::CapacityExceeded)
    );
    assert_eq!(
        eew_source::associate_with_evaluation_budget_detail(&inputs, &capped, &[previous], None),
        Err(SourceError::EvaluationBudgetExceeded)
    );
    assert_eq!(
        associate_with_previous(
            &inputs,
            &config,
            &[previous],
            Some(std::time::Instant::now())
        ),
        Err(SourceError::DeadlineExceeded)
    );
    let expired = inputs.remove(1);
    assert!(
        associate_with_previous(&inputs, &config, &[previous], None)?
            .hypotheses
            .is_empty(),
        "expired support must not sustain the fit"
    );
    inputs.push(Observation {
        onset_utc: UtcTimestamp::from_unix_nanos(ORIGIN + 48_000_000_000)?,
        ..expired
    });
    assert!(
        associate_with_previous(&inputs, &config, &[previous], None)?
            .hypotheses
            .is_empty(),
        "current residuals must be recomputed"
    );
    Ok(())
}

#[test]
fn exploratory_seeds_cannot_replace_station_support_or_acceptance() -> Result<(), Box<dyn Error>> {
    let (mut config, data) = off_grid_case()?;
    assert!(associate(&data[..3], &config)?.hypotheses.is_empty());
    let mut duplicate_stations = data.clone();
    for observation in &mut duplicate_stations {
        observation.station_id = "CI.ONE".to_owned();
    }
    let unsupported = associate(&duplicate_stations, &config)?;
    assert!(unsupported.hypotheses.is_empty());
    assert_eq!(unsupported.unassigned_ids.len(), 4);
    assert_eq!(unsupported.evaluations, 16);

    let mut inconsistent = data.clone();
    inconsistent[3].onset_utc =
        UtcTimestamp::from_unix_nanos(inconsistent[3].onset_utc.unix_nanos() + 100_000_000_000)?;
    let refused = associate(&inconsistent, &config)?;
    assert!(refused.hypotheses.is_empty());
    assert_eq!(refused.unassigned_ids.len(), 4);
    assert!(refused.evaluations > 16, "exploration must actually run");
    config.maximum_distance_km = 1.0;
    assert!(associate(&data, &config)?.hypotheses.is_empty());
    config.minimum_stations = 3;
    assert!(matches!(
        associate(&data, &config),
        Err(SourceError::InvalidConfig(_))
    ));
    Ok(())
}

#[test]
fn exploratory_work_deadline_and_zero_round_limits_refuse_without_partial_fit()
-> Result<(), Box<dyn Error>> {
    let (mut config, data) = off_grid_case()?;
    config.refinement_rounds = 0;
    let result = associate(&data, &config)?;
    assert!(result.hypotheses.is_empty());
    assert_eq!(result.evaluations, 16);
    config.refinement_rounds = 4;
    for budget in [16, 500] {
        // 500 permits the coarse grid and one whole exploratory grid, which
        // contains an accepted fit. The remaining beam must still finish.
        config.maximum_evaluations = budget;
        assert_eq!(
            associate(&data, &config),
            Err(SourceError::CapacityExceeded)
        );
    }
    config.maximum_evaluations = 2_000_000;
    assert_eq!(
        eew_source::associate_with_deadline(&data, &config, std::time::Instant::now()),
        Err(SourceError::DeadlineExceeded)
    );
    Ok(())
}

#[test]
fn exploratory_fits_keep_events_separate_and_leave_inconsistent_noise_unassigned()
-> Result<(), Box<dyn Error>> {
    let (config, mut data) = off_grid_case()?;
    let second = GeoPoint::new(35.1, -118.05, 10.0)?;
    data.extend(
        observations(&config, second, ORIGIN + 20_000_000_000, "second")?
            .into_iter()
            .filter(|observation| observation.phase == Phase::P)
            .take(4),
    );
    data.push(Observation {
        id: "noise".to_owned(),
        station_id: "CI.NOISE".to_owned(),
        onset_utc: UtcTimestamp::from_unix_nanos(ORIGIN + 240_000_000_000)?,
        phase: Phase::P,
        receiver: GeoPoint::new(35.15, -118.3, -0.1)?,
    });
    let result = associate(&data, &config)?;
    assert_eq!(result.hypotheses.len(), 2);
    assert_eq!(result.unassigned_ids, vec!["noise"]);
    let assigned: Vec<_> = result
        .hypotheses
        .iter()
        .flat_map(|fit| &fit.observation_ids)
        .collect();
    assert_eq!(
        assigned.len(),
        assigned.iter().copied().collect::<BTreeSet<_>>().len()
    );
    for (point, origin) in [
        (GeoPoint::new(35.0, -118.0, 10.0)?, ORIGIN),
        (second, ORIGIN + 20_000_000_000),
    ] {
        assert!(
            result
                .hypotheses
                .iter()
                .any(|fit| great_circle_km(&fit.hypocenter, &point) < 0.1
                    && (fit.origin_utc.unix_nanos() - origin).abs() < 20_000_000)
        );
    }
    data.reverse();
    assert_eq!(associate(&data, &config)?, result);
    Ok(())
}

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
fn declared_depths_recover_a_deep_source_and_share_one_work_budget() -> Result<(), Box<dyn Error>> {
    let mut config = config()?;
    let point = GeoPoint::new(35.013, -118.027, 28.0)?;
    let mut data = observations(&config, point, ORIGIN, "deep")?;
    let legacy = associate(&data, &config)?;
    config.additional_depths_km = vec![5.0, 28.0, 40.0];

    let result = associate(&data, &config)?;
    assert_eq!(result.hypotheses.len(), 1);
    let fit = &result.hypotheses[0];
    assert_eq!(
        fit.hypocenter.depth_km().to_bits(),
        point.depth_km().to_bits()
    );
    assert_eq!(fit.observation_ids.len(), data.len());
    assert!(great_circle_km(&fit.hypocenter, &point) < 0.1);
    assert!((fit.origin_utc.unix_nanos() - ORIGIN).abs() < 10_000_000);
    assert!(fit.rms_seconds < 0.01);
    assert!(result.evaluations > legacy.evaluations);
    data.reverse();
    assert_eq!(associate(&data, &config)?, result);

    config.maximum_evaluations = result.evaluations;
    assert_eq!(associate(&data, &config)?, result);
    config.maximum_evaluations -= 1;
    assert_eq!(
        associate(&data, &config),
        Err(SourceError::CapacityExceeded)
    );
    Ok(())
}

#[test]
fn invalid_or_repeated_declared_depths_are_refused() -> Result<(), Box<dyn Error>> {
    let mut config = config()?;
    for depths in [
        vec![f64::NAN],
        vec![-0.1],
        vec![80.1],
        vec![10.0],
        vec![8.0, 8.0],
        vec![-0.0, 0.0],
        vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0],
    ] {
        config.additional_depths_km = depths;
        assert!(matches!(
            config.validate(),
            Err(SourceError::InvalidConfig(_))
        ));
    }
    config.additional_depths_km = vec![0.0, 80.0];
    config.validate()?;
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
