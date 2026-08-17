//! Bounded parser for the SCEDC annual catalog, and station-window intersection.
//!
//! The catalog is a fixed-column text listing. This parses it strictly, rejects
//! malformed rows rather than skipping them silently, and reports which events
//! could plausibly have produced a first arrival inside an acquired station-day.
//!
//! Arrival times here are **plausibility bounds, not picks**. They come from a
//! straight-line distance and a constant crustal velocity, which is a screening
//! device for deciding which intervals deserve attention. A catalog-unmatched
//! interval is not thereby noise: the catalog is incomplete below its
//! completeness magnitude, and this screen inherits that incompleteness.

use std::path::Path;

use anyhow::{Context, Result, ensure};
use eew_ingest::sha256_lower_hex;
use serde::Serialize;

use super::{CATALOG_SCHEMA, storage::read_bounded};

const MAX_CATALOG_BYTES: u64 = 64 * 1_048_576;
const MAX_CATALOG_ROWS: usize = 500_000;
const MAX_REPORTED_REJECTIONS: usize = 32;

/// Nominal crustal P velocity used only to bound a plausible first arrival.
/// Southern California crustal P is roughly 5.5–6.5 km/s; the fast end is used
/// so the screen errs toward including events rather than excluding them.
const NOMINAL_P_VELOCITY_KM_S: f64 = 6.5;

/// Nominal crustal S velocity, used for the trailing edge of the window.
const NOMINAL_S_VELOCITY_KM_S: f64 = 3.4;

const EARTH_RADIUS_KM: f64 = 6371.0;

#[derive(Clone, Copy, Debug, Serialize)]
pub(crate) struct StationSite {
    pub(crate) code: &'static str,
    pub(crate) latitude_degrees: f64,
    pub(crate) longitude_degrees: f64,
}

/// Sites of the acquired smoke-corpus stations, taken from their StationXML.
const SMOKE_STATIONS: [StationSite; 2] = [
    StationSite {
        code: "GSC",
        latitude_degrees: 35.301_77,
        longitude_degrees: -116.805_74,
    },
    StationSite {
        code: "PASC",
        latitude_degrees: 34.171_41,
        longitude_degrees: -118.185_23,
    },
];

#[derive(Clone, Debug, Serialize)]
pub(crate) struct CatalogEvent {
    pub(crate) event_id: String,
    pub(crate) origin_utc: String,
    pub(crate) origin_unix_nanos: i64,
    pub(crate) event_type: String,
    pub(crate) magnitude: f64,
    pub(crate) magnitude_type: String,
    pub(crate) latitude_degrees: f64,
    pub(crate) longitude_degrees: f64,
    pub(crate) depth_km: f64,
    pub(crate) quality: String,
    pub(crate) phase_count: u32,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct StationIntersection {
    pub(crate) station: &'static str,
    pub(crate) epicentral_distance_km: f64,
    pub(crate) hypocentral_distance_km: f64,
    pub(crate) plausible_p_arrival_unix_nanos: i64,
    pub(crate) plausible_s_arrival_unix_nanos: i64,
    pub(crate) inside_acquired_window: bool,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct EventIntersection {
    pub(crate) event: CatalogEvent,
    pub(crate) stations: Vec<StationIntersection>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct CatalogReport {
    pub(crate) schema_version: &'static str,
    pub(crate) catalog_object: String,
    pub(crate) catalog_bytes: u64,
    pub(crate) catalog_sha256: String,
    pub(crate) parsed_event_count: usize,
    pub(crate) rejected_row_count: usize,
    pub(crate) rejections: Vec<String>,
    pub(crate) window_start_utc: String,
    pub(crate) window_end_utc: String,
    pub(crate) events_with_origin_in_window: usize,
    pub(crate) events_with_plausible_arrival_in_window: usize,
    pub(crate) largest_magnitude_in_window: Option<f64>,
    pub(crate) nearest_event_km: Option<f64>,
    pub(crate) intersections: Vec<EventIntersection>,
    pub(crate) nominal_p_velocity_km_s: f64,
    pub(crate) nominal_s_velocity_km_s: f64,
    pub(crate) qualification: &'static str,
}

/// Parse the annual catalog and intersect it with an acquired UTC day range.
///
/// `window_start_utc` and `window_end_utc` are inclusive-exclusive UTC instants
/// expressed as `YYYY-MM-DDTHH:MM:SSZ`.
pub(crate) fn intersect_catalog(
    catalog: &Path,
    window_start_utc: &str,
    window_end_utc: &str,
    maximum_distance_km: f64,
) -> Result<Vec<u8>> {
    let bytes = read_bounded(catalog, MAX_CATALOG_BYTES, "SCEDC catalog")?;
    let catalog_sha256 = sha256_lower_hex(&bytes);
    let text = std::str::from_utf8(&bytes).context("catalog is not UTF-8")?;
    let start_nanos = parse_utc_second(window_start_utc)?;
    let end_nanos = parse_utc_second(window_end_utc)?;
    ensure!(
        end_nanos > start_nanos,
        "window end must follow window start"
    );
    ensure!(
        maximum_distance_km > 0.0 && maximum_distance_km.is_finite(),
        "maximum distance must be positive and finite"
    );

    let mut events = Vec::new();
    let mut rejections = Vec::new();
    let mut rejected = 0_usize;
    for (index, line) in text.lines().enumerate() {
        if events.len() >= MAX_CATALOG_ROWS {
            break;
        }
        let trimmed = line.trim_end();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        match parse_row(trimmed) {
            Ok(event) => events.push(event),
            Err(error) => {
                rejected = rejected.saturating_add(1);
                if rejections.len() < MAX_REPORTED_REJECTIONS {
                    rejections.push(format!("line {}: {error}", index.saturating_add(1)));
                }
            }
        }
    }

    let mut intersections = Vec::new();
    let mut origin_in_window = 0_usize;
    let mut arrival_in_window = 0_usize;
    let mut largest_magnitude: Option<f64> = None;
    let mut nearest_km: Option<f64> = None;

    for event in events.iter() {
        let origin_inside =
            event.origin_unix_nanos >= start_nanos && event.origin_unix_nanos < end_nanos;
        let mut stations = Vec::new();
        let mut any_arrival_inside = false;
        let mut event_nearest = f64::INFINITY;

        for site in SMOKE_STATIONS {
            let epicentral = great_circle_km(
                event.latitude_degrees,
                event.longitude_degrees,
                site.latitude_degrees,
                site.longitude_degrees,
            );
            if epicentral > maximum_distance_km {
                continue;
            }
            let hypocentral = (epicentral * epicentral + event.depth_km * event.depth_km).sqrt();
            let p_arrival =
                event.origin_unix_nanos + travel_time_nanos(hypocentral, NOMINAL_P_VELOCITY_KM_S);
            let s_arrival =
                event.origin_unix_nanos + travel_time_nanos(hypocentral, NOMINAL_S_VELOCITY_KM_S);
            let inside = p_arrival >= start_nanos && p_arrival < end_nanos;
            any_arrival_inside |= inside;
            event_nearest = event_nearest.min(epicentral);
            stations.push(StationIntersection {
                station: site.code,
                epicentral_distance_km: round6(epicentral),
                hypocentral_distance_km: round6(hypocentral),
                plausible_p_arrival_unix_nanos: p_arrival,
                plausible_s_arrival_unix_nanos: s_arrival,
                inside_acquired_window: inside,
            });
        }

        if origin_inside {
            origin_in_window = origin_in_window.saturating_add(1);
        }
        if any_arrival_inside {
            arrival_in_window = arrival_in_window.saturating_add(1);
            largest_magnitude = Some(
                largest_magnitude.map_or(event.magnitude, |value: f64| value.max(event.magnitude)),
            );
            if event_nearest.is_finite() {
                nearest_km =
                    Some(nearest_km.map_or(event_nearest, |value: f64| value.min(event_nearest)));
            }
            intersections.push(EventIntersection {
                event: event.clone(),
                stations,
            });
        }
    }

    intersections.sort_by(|left, right| {
        right
            .event
            .magnitude
            .total_cmp(&left.event.magnitude)
            .then_with(|| {
                left.event
                    .origin_unix_nanos
                    .cmp(&right.event.origin_unix_nanos)
            })
    });

    let report = CatalogReport {
        schema_version: CATALOG_SCHEMA,
        catalog_object: catalog.display().to_string().replace('\\', "/"),
        catalog_bytes: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
        catalog_sha256,
        parsed_event_count: events.len(),
        rejected_row_count: rejected,
        rejections,
        window_start_utc: window_start_utc.to_owned(),
        window_end_utc: window_end_utc.to_owned(),
        events_with_origin_in_window: origin_in_window,
        events_with_plausible_arrival_in_window: arrival_in_window,
        largest_magnitude_in_window: largest_magnitude,
        nearest_event_km: nearest_km.map(round6),
        intersections,
        nominal_p_velocity_km_s: NOMINAL_P_VELOCITY_KM_S,
        nominal_s_velocity_km_s: NOMINAL_S_VELOCITY_KM_S,
        qualification: concat!(
            "catalog screening only; arrival times are constant-velocity plausibility ",
            "bounds and not picks, the catalog is incomplete below its completeness ",
            "magnitude, and an unmatched interval is not established as noise"
        ),
    };
    super::serialize_pretty(&report)
}

/// One fixed-column SCEDC catalog row.
///
/// Parsed by whitespace fields rather than byte offsets, because the published
/// listing pads columns to fit its widest value and a byte-offset reader would
/// break the first time a field grew.
fn parse_row(line: &str) -> Result<CatalogEvent> {
    let fields = line.split_whitespace().collect::<Vec<_>>();
    ensure!(
        fields.len() >= 13,
        "expected at least 13 whitespace-separated fields, found {}",
        fields.len()
    );
    let origin_unix_nanos = parse_catalog_instant(fields[0], fields[1])?;
    let magnitude = fields[4]
        .parse::<f64>()
        .with_context(|| format!("parse magnitude {:?}", fields[4]))?;
    let latitude = fields[6]
        .parse::<f64>()
        .with_context(|| format!("parse latitude {:?}", fields[6]))?;
    let longitude = fields[7]
        .parse::<f64>()
        .with_context(|| format!("parse longitude {:?}", fields[7]))?;
    let depth = fields[8]
        .parse::<f64>()
        .with_context(|| format!("parse depth {:?}", fields[8]))?;
    let phase_count = fields[11]
        .parse::<u32>()
        .with_context(|| format!("parse phase count {:?}", fields[11]))?;
    ensure!(
        (-90.0..=90.0).contains(&latitude) && (-180.0..=180.0).contains(&longitude),
        "epicentre is outside valid coordinates"
    );
    ensure!(
        (-10.0..=1000.0).contains(&depth),
        "depth is outside a plausible range"
    );

    Ok(CatalogEvent {
        event_id: fields[10].to_owned(),
        origin_utc: format!("{}T{}Z", fields[0].replace('/', "-"), fields[1]),
        origin_unix_nanos,
        event_type: fields[2].to_owned(),
        magnitude,
        magnitude_type: fields[5].to_owned(),
        latitude_degrees: latitude,
        longitude_degrees: longitude,
        depth_km: depth,
        quality: fields[9].to_owned(),
        phase_count,
    })
}

/// `YYYY/MM/DD` plus `HH:MM:SS.ss` to Unix nanoseconds.
fn parse_catalog_instant(date: &str, time: &str) -> Result<i64> {
    let mut date_parts = date.split('/');
    let year = date_parts.next().context("missing year")?.parse::<i32>()?;
    let month = date_parts.next().context("missing month")?.parse::<u32>()?;
    let day = date_parts.next().context("missing day")?.parse::<u32>()?;
    ensure!(date_parts.next().is_none(), "unexpected date component");

    let mut time_parts = time.split(':');
    let hour = time_parts.next().context("missing hour")?.parse::<u32>()?;
    let minute = time_parts
        .next()
        .context("missing minute")?
        .parse::<u32>()?;
    let seconds = time_parts
        .next()
        .context("missing seconds")?
        .parse::<f64>()?;
    ensure!(time_parts.next().is_none(), "unexpected time component");
    ensure!(
        (1..=12).contains(&month) && (1..=31).contains(&day) && hour < 24 && minute < 60,
        "calendar field is out of range"
    );
    // SCEDC rows carry a leap-second-free civil clock; 60.xx is not expected.
    ensure!(
        (0.0..60.0).contains(&seconds),
        "seconds field is out of range"
    );

    let days = days_from_civil(year, month, day)?;
    let whole_seconds = days
        .checked_mul(86_400)
        .and_then(|value| value.checked_add(i64::from(hour) * 3_600))
        .and_then(|value| value.checked_add(i64::from(minute) * 60))
        .context("civil time overflow")?;
    #[expect(
        clippy::cast_possible_truncation,
        reason = "the catalog resolves to hundredths of a second, far inside i64 nanoseconds"
    )]
    let fractional_nanos = (seconds * 1_000_000_000.0).round() as i64;
    whole_seconds
        .checked_mul(1_000_000_000)
        .and_then(|value| value.checked_add(fractional_nanos))
        .context("origin time overflow")
}

/// Days since the Unix epoch, by Howard Hinnant's civil-date algorithm.
fn days_from_civil(year: i32, month: u32, day: u32) -> Result<i64> {
    let year = i64::from(year) - i64::from(month <= 2);
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month = i64::from(month);
    let day = i64::from(day);
    let day_of_year = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    Ok(era * 146_097 + day_of_era - 719_468)
}

fn parse_utc_second(value: &str) -> Result<i64> {
    ensure!(
        value.len() == 20 && value.as_bytes()[10] == b'T' && value.ends_with('Z'),
        "instant {value:?} must use YYYY-MM-DDTHH:MM:SSZ"
    );
    parse_catalog_instant(&value[..10].replace('-', "/"), &value[11..19])
}

fn great_circle_km(latitude_a: f64, longitude_a: f64, latitude_b: f64, longitude_b: f64) -> f64 {
    let phi_a = latitude_a.to_radians();
    let phi_b = latitude_b.to_radians();
    let delta_phi = (latitude_b - latitude_a).to_radians();
    let delta_lambda = (longitude_b - longitude_a).to_radians();
    let haversine = (delta_phi / 2.0).sin().powi(2)
        + phi_a.cos() * phi_b.cos() * (delta_lambda / 2.0).sin().powi(2);
    2.0 * EARTH_RADIUS_KM * haversine.sqrt().atan2((1.0 - haversine).sqrt())
}

fn travel_time_nanos(distance_km: f64, velocity_km_s: f64) -> i64 {
    let seconds = distance_km / velocity_km_s;
    #[expect(
        clippy::cast_possible_truncation,
        reason = "screening travel times are seconds to minutes, far inside i64 nanoseconds"
    )]
    let nanos = (seconds * 1_000_000_000.0).round() as i64;
    nanos
}

fn round6(value: f64) -> f64 {
    (value * 1_000_000.0).round() / 1_000_000.0
}

#[cfg(test)]
mod tests {
    use super::{days_from_civil, great_circle_km, parse_row, travel_time_nanos};

    #[test]
    fn a_real_catalog_row_parses_into_typed_fields() -> Result<(), Box<dyn std::error::Error>> {
        let row =
            "2017/01/01 00:04:06.48 eq  l 1.59 l    32.965 -115.558   3.6 A 37775776   39 1679";
        let event = parse_row(row)?;
        assert_eq!(event.event_id, "37775776");
        assert_eq!(event.event_type, "eq");
        assert!((event.magnitude - 1.59).abs() < 1e-9);
        assert!((event.latitude_degrees - 32.965).abs() < 1e-9);
        assert!((event.longitude_degrees + 115.558).abs() < 1e-9);
        assert!((event.depth_km - 3.6).abs() < 1e-9);
        assert_eq!(event.quality, "A");
        assert_eq!(event.phase_count, 39);
        assert_eq!(event.origin_utc, "2017-01-01T00:04:06.48Z");
        Ok(())
    }

    #[test]
    fn malformed_rows_are_rejected_rather_than_skipped() {
        for bad in [
            "2017/01/01 00:04:06.48 eq",
            "2017/13/01 00:04:06.48 eq  l 1.59 l 32.9 -115.5 3.6 A 1 39 1679",
            "2017/01/01 25:04:06.48 eq  l 1.59 l 32.9 -115.5 3.6 A 1 39 1679",
            "2017/01/01 00:04:06.48 eq  l 1.59 l 99.9 -115.5 3.6 A 1 39 1679",
        ] {
            assert!(parse_row(bad).is_err(), "expected rejection for {bad:?}");
        }
    }

    #[test]
    fn civil_dates_and_distances_are_exact_enough_to_screen() {
        assert_eq!(days_from_civil(1970, 1, 1).expect("epoch"), 0);
        assert_eq!(days_from_civil(2017, 1, 1).expect("2017"), 17_167);
        // 2017-010 is 10 January 2017.
        assert_eq!(days_from_civil(2017, 1, 10).expect("day"), 17_176);

        // GSC to PASC, cross-checked against an independent haversine at
        // 178.01 km.
        let distance = great_circle_km(35.301_77, -116.805_74, 34.171_41, -118.185_23);
        assert!(
            (177.9..178.1).contains(&distance),
            "GSC-PASC separation was {distance} km"
        );
        // 65 km at 6.5 km/s is 10 s.
        assert_eq!(travel_time_nanos(65.0, 6.5), 10_000_000_000);
    }
}
