use super::{Projected, cache::ProjectionCache, tests::live_motion_fixture};
use crate::{
    client::{BackendView, Connection},
    scene,
};
use eew_backend::live_station::{
    motion::withdrawals,
    nowcast::{MotionConfigurations, Publisher},
};
use eew_core::{Clock, ManualClock};
use eew_domain::{
    ContentHash, DurationNanos, MonotonicTimestamp, ServerReceiptTimestamp, UtcTimestamp,
};
use eew_products::{
    direct_motion::{DirectMotionNowcast, NowcastConfig},
    grid::Grid,
    ground_motion::{CellQuality, ProductKind},
    ground_motion_v2::MotionPeaks,
};
use eew_protocol::{BackendMode, Lifecycle, OpaqueId, ProductEnvelope, Sha256Hex};
use eew_viz::{
    inspect::{CellValue, Hold},
    layers::LayerSet,
    layout::Rect,
    ramp::Measure,
    raster::Command,
};
use sha2::{Digest, Sha256};
use std::{
    error::Error,
    sync::Arc,
    time::{Duration, Instant},
};

fn originals() -> Result<(Publisher, ManualClock, [ProductEnvelope; 2]), Box<dyn Error>> {
    let template = live_motion_fixture();
    let utc = template.created_utc.utc();
    let start = UtcTimestamp::from_unix_nanos(utc.unix_nanos() - 20_000_000)?;
    let clock = ManualClock::new(
        ServerReceiptTimestamp::new(utc),
        MonotonicTimestamp::from_nanos(1_000_000_000),
    );
    let station = |index: u8,
                   longitude: f64,
                   pga: f64,
                   pgv: f64|
     -> Result<ProductEnvelope, Box<dyn Error>> {
        let mut station = template.clone();
        station.product_id = OpaqueId::new("motion", format!("motion.regional.{index}"))?;
        station.producer.configuration_sha256 =
            Sha256Hex::from_content_hash(ContentHash::from_bytes([index; 32]));
        station.payload["observation_id"] = serde_json::json!(station.product_id.as_str());
        station.payload["station_id"] = serde_json::json!(format!("XF.REG{index}.00"));
        station.payload["location"] =
            serde_json::json!({"latitude_deg":35.0,"longitude_deg":longitude,"depth_km":0.0});
        station.payload["session_start_utc"] = serde_json::to_value(start)?;
        station.payload["pgv"] = station.payload["pga"].clone();
        station.payload["pgv"]["units"] = serde_json::json!("m/s");
        for (key, peak) in [("pga", pga), ("pgv", pgv)] {
            station.payload[key]["peaks"] = serde_json::to_value(MotionPeaks {
                z_up: 0.0,
                north: 0.0,
                east: peak,
                horizontal_vector: peak,
                three_component_vector: peak,
            })?;
        }
        Ok(station)
    };
    let stations = [
        station(1, -117.05, 0.4, 0.05)?,
        station(2, -117.055, 0.2, 0.02)?,
    ];
    let configs = MotionConfigurations::ByStation(
        stations
            .iter()
            .enumerate()
            .map(|(i, p)| (format!("XF.REG{}", i + 1), p.producer.configuration_sha256))
            .collect(),
    );
    let config = NowcastConfig {
        grid: Grid::new("regional-authored", 34.9, 35.1, -117.1, -116.9, 1, 2)?,
        radius_km: 1.0,
        decay_exponent: 1.2,
        extrapolation_radius_km: 1.0,
        maximum_data_age_nanos: 20_000_000_000,
    };
    let publisher = Publisher::new_regional_working(
        &template.producer,
        &serde_json::to_vec(&config)?,
        ContentHash::from_bytes([3; 32]),
        start,
        configs,
        16,
    )?;
    Ok((publisher, clock, stations))
}

fn view(
    products: Vec<ProductEnvelope>,
    anchor: Instant,
    monotonic: MonotonicTimestamp,
) -> BackendView {
    BackendView {
        mode: Some(BackendMode::LiveShadow),
        connection: Connection::Compatible,
        products: products.into(),
        latest_publication_monotonic: Some(monotonic),
        publication_received_at: anchor,
        ..BackendView::default()
    }
}

#[test]
fn regional_nowcast_map_and_inspector_hold_exact_support_until_native_station_loss()
-> Result<(), Box<dyn Error>> {
    let (mut owner, clock, stations) = originals()?;
    let grids = owner.update(&stations, &clock)?;
    assert_eq!(grids.len(), 2);
    let received = Instant::now();
    let backend = view(grids.clone(), received, clock.now()?.monotonic);
    let projection = Projected::from_backend(&backend, received);
    assert_eq!(projection.direct_nowcasts().len(), 2);
    assert!(projection.source_predictions().is_empty());
    assert!(projection.station_motion().is_empty());
    assert!(projection.hypocenter().is_none());
    let viewport = Rect::new(0.0, 0.0, 640.0, 480.0);
    let camera = scene::fitted_camera(&projection, viewport, 1.0)?.ok_or("regional camera")?;
    let transform =
        scene::map_projection(&projection, Some(&camera)).ok_or("regional transform")?;
    let layers = LayerSet::default();
    for (index, (measure, units, expected)) in
        [(Measure::Pga, "m/s^2", 0.4), (Measure::Pgv, "m/s", 0.05)]
            .into_iter()
            .enumerate()
    {
        let field = projection
            .direct_nowcast(measure)
            .ok_or("native regional field")?;
        assert_eq!(field.product_id, grids[index].product_id.as_str());
        assert_eq!(serde_json::to_value(field)?, grids[index].payload);
        assert_eq!(field.cells[0].value_si, Some(expected));
        assert_eq!(field.cells[1].value_si, None);
        assert_eq!(projection.numeric_cells(measure), 1);
        assert_eq!(field.inputs.len(), 2);
        for (input, station) in field.inputs.iter().zip(&stations) {
            assert_eq!(input.motion.observation_id, station.product_id.as_str());
            assert_eq!(
                input.payload_sha256,
                format!(
                    "{:x}",
                    Sha256::digest(serde_json::to_vec(&station.payload)?)
                )
            );
        }
        let map = scene::build(
            &projection,
            Some(&camera),
            viewport,
            1_000_000.0,
            scene::SceneOptions {
                cell_edges: true,
                measure,
                layers: &layers,
                pinned: None,
                show_sites: true,
                selected_site_id: None,
                selected_motion_id: None,
            },
        );
        let pixels: Vec<_> = map
            .commands()
            .iter()
            .filter_map(|c| {
                if let Command::FieldCell { row, column, .. } = *c {
                    Some((row, column))
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(pixels, [(0, 0)]);
        for (col, value, support) in [
            (
                0,
                CellValue::ReportedUnknownUncertainty { value: expected },
                2,
            ),
            (
                1,
                CellValue::Withheld {
                    quality: CellQuality::Missing,
                },
                0,
            ),
        ] {
            let focus = scene::Focus {
                point: transform.project_point(&field.config.grid.cell_center(0, col)?),
                hold: Hold::Pinned,
            };
            let inspected = scene::inspect(&projection, Some(&camera), None, &focus, measure)
                .ok_or("regional cell inspection")?;
            let row = inspected
                .products
                .iter()
                .find(|row| row.kind == ProductKind::DirectObservedNowcast)
                .and_then(|row| row.availability.present())
                .ok_or("original cell row")?;
            assert_eq!(row.value, value);
            assert_eq!(row.units, units);
            assert_eq!(row.support_count, support);
        }
    }
    assert_eq!(backend.products.as_ref(), grids.as_slice());

    clock.advance(DurationNanos::from_nanos(1_000_000_000))?;
    let lost_one = withdrawals(&stations[..1], clock.now()?, "authored station loss")?;
    let revised = owner.update(&lost_one, &clock)?;
    let later = received + Duration::from_secs(1);
    let revised_projection =
        Projected::from_backend(&view(revised.clone(), later, clock.now()?.monotonic), later);
    for (measure, expected) in [(Measure::Pga, 0.2), (Measure::Pgv, 0.02)] {
        let field = revised_projection
            .direct_nowcast(measure)
            .ok_or("remaining station")?;
        assert_eq!(field.revision, 2);
        assert_eq!(field.inputs.len(), 1);
        assert_eq!(
            field.inputs[0].motion.observation_id,
            stations[1].product_id.as_str()
        );
        assert_eq!(field.cells[0].value_si, Some(expected));
        assert_eq!(field.cells[1].value_si, None);
    }
    let lost_last = withdrawals(&stations[1..], clock.now()?, "last authored station lost")?;
    let terminal = owner.update(&lost_last, &clock)?;
    assert_eq!(terminal.len(), 2);
    for (old, expired) in revised.iter().zip(&terminal) {
        assert_eq!(old.product_id, expired.product_id);
        assert_eq!(old.payload, expired.payload);
        assert_eq!(expired.lifecycle, Lifecycle::Expired);
    }
    let terminal = view(terminal, later, clock.now()?.monotonic);
    let withdrawn_projection = Projected::from_backend(&terminal, later);
    assert!(withdrawn_projection.direct_nowcasts().is_empty());
    assert!(withdrawn_projection.ledger.iter().all(|row| !row.drawn));
    Ok(())
}

#[test]
fn regional_nowcast_uses_its_exact_original_completion_and_expiry_for_idle_repaint()
-> Result<(), Box<dyn Error>> {
    let (mut owner, clock, stations) = originals()?;
    let grids = owner.update(&stations, &clock)?;
    let field: DirectMotionNowcast = serde_json::from_value(grids[0].payload.clone())?;
    let timing = field.live_timing.ok_or("original regional clock cut")?;
    let start = timing.completed_monotonic.nanos();
    let expiry = timing.expiry_monotonic.nanos();
    assert_eq!(expiry - start, 30_000_000_000);
    let received = Instant::now();
    let backend = Arc::new(view(
        grids.clone(),
        received,
        MonotonicTimestamp::from_nanos(start - 1),
    ));
    let mut cache = ProjectionCache::default();
    let mut projected = Projected::default();
    assert!(cache.refresh(&backend, received, &mut projected));
    assert!(
        projected.direct_nowcasts().is_empty(),
        "the original field has not completed"
    );
    assert_eq!(cache.repaint_after(received), Some(Duration::from_nanos(1)));

    let completed = received + Duration::from_nanos(1);
    assert!(cache.refresh(&backend, completed, &mut projected));
    assert_eq!(projected.direct_nowcasts().len(), 2);
    assert_eq!(
        cache.repaint_after(completed),
        Some(Duration::from_secs(30))
    );

    let last = received + Duration::from_secs(30);
    assert!(!cache.refresh(&backend, last, &mut projected));
    assert_eq!(projected.direct_nowcasts().len(), 2);
    assert_eq!(cache.repaint_after(last), Some(Duration::from_nanos(1)));

    let expired = last + Duration::from_nanos(1);
    assert!(cache.refresh(&backend, expired, &mut projected));
    assert!(projected.direct_nowcasts().is_empty());
    assert!(
        projected
            .ledger
            .iter()
            .all(|row| !row.drawn && row.display_withheld_reason.is_some())
    );
    assert_eq!(backend.products.as_ref(), grids.as_slice());
    Ok(())
}
