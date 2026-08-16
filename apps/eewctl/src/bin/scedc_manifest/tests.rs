use std::{error::Error, fs};

use anyhow::Result;

use super::{
    model::{
        AvailabilitySnapshot, AvailabilitySource, ObjectAvailability, ObjectKind, PlanRequest,
    },
    planner::{build_manifest, continuous_waveform_key},
    storage::{read_bounded, write_create_new},
};

fn require_error<T>(result: Result<T>, message: &str) -> Result<anyhow::Error> {
    match result {
        Ok(_) => anyhow::bail!("{message}"),
        Err(error) => Ok(error),
    }
}

fn smoke_request() -> Result<PlanRequest, Box<dyn Error>> {
    Ok(serde_json::from_str(
        r#"{
  "schema_version": "eew.scedc-corpus-plan.request/1",
  "plan_id": "ci-gate-a-smoke-2017-010-011-v1",
  "stage": "smoke",
  "access_date": "2026-08-16",
  "stations": [
    {
      "station": "PASC",
      "location": "01",
      "channels": ["HHZ", "HHE", "HHN"],
      "split_role": "development",
      "rationale": "urban broadband path and metadata-epoch exercise"
    },
    {
      "station": "GSC",
      "location": "",
      "channels": ["HNZ", "HNN", "HNE"],
      "split_role": "development",
      "rationale": "strong-motion path and contrasting site"
    }
  ],
  "days": ["2017-011", "2017-010"]
}"#,
    )?)
}

#[test]
fn matches_the_scedc_reference_key_construction() -> Result<(), Box<dyn Error>> {
    let day = super::model::OrdinalDay::parse("2017-010")?;
    assert_eq!(
        continuous_waveform_key("GSC", "", "HNZ", day),
        "continuous_waveforms/2017/2017_010/CIGSC__HNZ___2017010.ms"
    );
    assert_eq!(
        continuous_waveform_key("PASC", "01", "HHZ", day),
        "continuous_waveforms/2017/2017_010/CIPASC_HHZ01_2017010.ms"
    );
    Ok(())
}

#[test]
fn builds_a_bounded_unresolved_smoke_manifest() -> Result<(), Box<dyn Error>> {
    let manifest = build_manifest(smoke_request()?)?;
    assert_eq!(manifest.projection.station_count, 2);
    assert_eq!(manifest.projection.day_count_per_station, 2);
    assert_eq!(manifest.projection.station_days, 4);
    assert_eq!(manifest.projection.waveform_object_count, 12);
    assert_eq!(manifest.projection.stationxml_object_count, 2);
    assert_eq!(manifest.projection.catalog_object_count, 1);
    assert_eq!(manifest.projection.total_object_count, 15);
    assert_eq!(manifest.projection.unresolved_object_count, 15);
    assert_eq!(manifest.limits.max_concurrent_s3_gets, 4);
    assert_eq!(manifest.limits.max_new_s3_requests_per_second, 2);
    assert_eq!(manifest.limits.max_transient_retries, 3);
    assert!(!manifest.projection.transfer_ready);
    assert_eq!(manifest.objects[0].key, "FDSNstationXML/CI/CI_GSC.xml");
    assert!(manifest.objects.iter().all(|object| object.network == "CI"));
    Ok(())
}

#[test]
fn complete_availability_makes_the_manifest_transfer_ready() -> Result<(), Box<dyn Error>> {
    let initial = build_manifest(smoke_request()?)?;
    let mut request = initial.request;
    request.availability = Some(AvailabilitySnapshot {
        source: AvailabilitySource::S3ListObjectsV2,
        observed_at_utc: "2026-08-16T07:00:00Z".to_owned(),
        objects: initial
            .objects
            .iter()
            .map(|object| ObjectAvailability {
                key: object.key.clone(),
                size_bytes: 1_024,
                etag: Some("fixture-etag".to_owned()),
            })
            .collect(),
    });
    let ready = build_manifest(request)?;
    assert!(ready.projection.transfer_ready);
    assert_eq!(ready.projection.unresolved_object_count, 0);
    assert_eq!(ready.projection.resolved_transfer_bytes, 15_360);
    Ok(())
}

#[test]
fn rejects_unplanned_availability_and_oversized_transfer() -> Result<(), Box<dyn Error>> {
    let mut unplanned = smoke_request()?;
    unplanned.availability = Some(AvailabilitySnapshot {
        source: AvailabilitySource::S3HeadObject,
        observed_at_utc: "2026-08-16T07:00:00Z".to_owned(),
        objects: vec![ObjectAvailability {
            key: "continuous_waveforms/2017/2017_010/CIEXTRA_HHZ___2017010.ms".to_owned(),
            size_bytes: 1,
            etag: None,
        }],
    });
    let error = require_error(
        build_manifest(unplanned),
        "unplanned availability must fail",
    )?;
    assert!(error.to_string().contains("unplanned key"));

    let initial = build_manifest(smoke_request()?)?;
    let mut oversized = initial.request;
    oversized.availability = Some(AvailabilitySnapshot {
        source: AvailabilitySource::S3ListObjectsV2,
        observed_at_utc: "2026-08-16T07:00:00Z".to_owned(),
        objects: initial
            .objects
            .iter()
            .map(|object| ObjectAvailability {
                key: object.key.clone(),
                size_bytes: 200_000_000,
                etag: None,
            })
            .collect(),
    });
    let error = require_error(build_manifest(oversized), "oversized plan must fail")?;
    assert!(error.to_string().contains("transfer-byte budget"));
    Ok(())
}

#[test]
fn build_is_order_independent_and_rejects_invalid_selection() -> Result<(), Box<dyn Error>> {
    let first = build_manifest(smoke_request()?)?;
    let mut reordered = smoke_request()?;
    reordered.stations.reverse();
    reordered.days.reverse();
    for station in &mut reordered.stations {
        station.channels.reverse();
    }
    assert_eq!(first, build_manifest(reordered)?);

    let mut duplicate = smoke_request()?;
    duplicate.days = vec!["2017-010".to_owned(), "2017-010".to_owned()];
    let error = require_error(build_manifest(duplicate), "duplicate days must fail")?;
    assert!(error.to_string().contains("unique"));

    let mut non_enz = smoke_request()?;
    non_enz.stations[0].channels = vec!["HH1".to_owned(), "HH2".to_owned(), "HHZ".to_owned()];
    let error = require_error(build_manifest(non_enz), "non-ENZ triad must fail")?;
    assert!(error.to_string().contains("E/N/Z"));

    let mut duplicate_station = smoke_request()?;
    let duplicate_code = duplicate_station.stations[0].station.clone();
    duplicate_station.stations[1].station = duplicate_code;
    duplicate_station.stations[1].location = "10".to_owned();
    let error = require_error(
        build_manifest(duplicate_station),
        "one station selected through multiple locations must fail in schema v1",
    )?;
    assert!(error.to_string().contains("one location/channel family"));
    Ok(())
}

#[test]
fn output_is_create_new_and_object_kinds_are_bounded() -> Result<(), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("manifest.json");
    write_create_new(&path, b"first\n")?;
    let error = require_error(
        write_create_new(&path, b"second\n"),
        "replacement must fail",
    )?;
    // The typed rejection lives in the source chain. `to_string()` on an
    // anyhow error yields only the outermost context, so assert on the
    // alternate form that renders the whole chain.
    assert!(
        format!("{error:#}").contains("already exists"),
        "create-new rejection did not report an existing object: {error:#}"
    );
    assert_eq!(fs::read(&path)?, b"first\n");
    assert_eq!(read_bounded(&path, 64, "test")?, b"first\n");

    let kinds = build_manifest(smoke_request()?)?
        .objects
        .iter()
        .map(|object| object.kind)
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        kinds,
        std::collections::BTreeSet::from([
            ObjectKind::ContinuousWaveform,
            ObjectKind::StationXml,
            ObjectKind::YearCatalog,
        ])
    );
    Ok(())
}
