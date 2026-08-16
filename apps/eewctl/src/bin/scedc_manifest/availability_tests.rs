use std::{collections::BTreeSet, error::Error};

use anyhow::Result;

use super::{
    availability::{
        ListedObject, ListingPurpose, ListingRequest, parse_listing_page, plan_listings, reconcile,
    },
    model::{
        AvailabilitySource, ObjectKind, OrdinalDay, PlanRequest, PlanStage, SplitRole,
        StationSelection,
    },
    planner::{build_manifest, continuous_station_day_prefix, continuous_waveform_key},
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

/// A plan at the exact ADR-0031 Gate A pilot cap: 8 stations, 30 days.
fn gate_a_full_scale_request() -> PlanRequest {
    PlanRequest {
        schema_version: super::REQUEST_SCHEMA.to_owned(),
        plan_id: "ci-gate-a-full-scale-fixture".to_owned(),
        stage: PlanStage::GateADevelopment,
        access_date: "2026-08-16".to_owned(),
        stations: (1..=8)
            .map(|index| StationSelection {
                station: format!("STA{index}"),
                location: "01".to_owned(),
                channels: vec!["HHZ".to_owned(), "HHN".to_owned(), "HHE".to_owned()],
                split_role: SplitRole::Development,
                rationale: "full-scale budget fixture".to_owned(),
            })
            .collect(),
        days: (1..=30).map(|day| format!("2017-{day:03}")).collect(),
        availability: None,
    }
}

/// Build a `ListObjectsV2` response in the shape S3 actually returns, including
/// the default namespace and quoted ETags.
fn listing_xml(prefix: &str, entries: &[(&str, u64)], continuation: Option<&str>) -> String {
    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <ListBucketResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\">\n\
         \x20 <Name>scedc-pds</Name>\n",
    );
    xml.push_str(&format!("  <Prefix>{prefix}</Prefix>\n"));
    xml.push_str(&format!("  <KeyCount>{}</KeyCount>\n", entries.len()));
    xml.push_str("  <MaxKeys>1000</MaxKeys>\n");
    xml.push_str(&format!(
        "  <IsTruncated>{}</IsTruncated>\n",
        continuation.is_some()
    ));
    for (key, size) in entries {
        xml.push_str(&format!(
            "  <Contents>\n\
             \x20   <Key>{key}</Key>\n\
             \x20   <LastModified>2019-05-01T00:00:00.000Z</LastModified>\n\
             \x20   <ETag>&quot;etag-{size}&quot;</ETag>\n\
             \x20   <Size>{size}</Size>\n\
             \x20   <StorageClass>INTELLIGENT_TIERING</StorageClass>\n\
             \x20 </Contents>\n"
        ));
    }
    if let Some(token) = continuation {
        xml.push_str(&format!(
            "  <NextContinuationToken>{token}</NextContinuationToken>\n"
        ));
    }
    xml.push_str("</ListBucketResult>\n");
    xml
}

fn planned_keys(requests: &[ListingRequest]) -> BTreeSet<String> {
    requests
        .iter()
        .flat_map(|listing| listing.expected_keys.iter().cloned())
        .collect()
}

/// Every planned key, reported present at a plausible continuous-day size.
fn observe_all(requests: &[ListingRequest]) -> Vec<ListedObject> {
    planned_keys(requests)
        .into_iter()
        .map(|key| ListedObject {
            key,
            size_bytes: 11_744_256,
            etag: Some("fixture-etag".to_owned()),
        })
        .collect()
}

#[test]
fn the_listing_plan_covers_every_planned_key_exactly_once() -> Result<(), Box<dyn Error>> {
    let manifest = build_manifest(smoke_request()?)?;
    let plan = plan_listings(&smoke_request()?)?;

    let mut seen = Vec::new();
    for listing in &plan.requests {
        seen.extend(listing.expected_keys.iter().cloned());
    }
    let unique = seen.iter().cloned().collect::<BTreeSet<_>>();
    assert_eq!(seen.len(), unique.len(), "a key was listed by two requests");

    let expected = manifest
        .objects
        .iter()
        .map(|object| object.key.clone())
        .collect::<BTreeSet<_>>();
    assert_eq!(unique, expected);

    // 2 stations x 2 days continuous, plus one per station for StationXML,
    // plus one for the 2017 catalog.
    assert_eq!(plan.listing_request_count, 7);
    assert_eq!(plan.planned_object_count, 15);
    assert_eq!(plan.total_remote_operations, 22);
    assert_eq!(plan.max_total_remote_operations, 25);
    assert_eq!(plan.payload_bytes_requested, 0);
    Ok(())
}

#[test]
fn every_continuous_prefix_carries_its_network_and_covers_its_keys() -> Result<(), Box<dyn Error>> {
    let plan = plan_listings(&smoke_request()?)?;
    let continuous = plan
        .requests
        .iter()
        .filter(|listing| listing.purpose == ListingPurpose::ContinuousStationDay)
        .collect::<Vec<_>>();
    assert_eq!(continuous.len(), 4);

    for listing in continuous {
        // The archive holds AZ under the same day directory and sorts it ahead
        // of CI, so an unfiltered day prefix would acquire another operator's
        // data along with an attribution obligation the manifest never took on.
        let day_directory = listing
            .prefix
            .rsplit_once('/')
            .map(|(directory, _)| directory)
            .expect("continuous prefix must contain a day directory");
        let name_prefix = listing
            .prefix
            .strip_prefix(&format!("{day_directory}/"))
            .expect("prefix must extend its day directory");
        assert!(
            name_prefix.starts_with("CI"),
            "prefix {:?} does not filter by network",
            listing.prefix
        );
        assert!(!listing.expected_keys.is_empty());
        for key in &listing.expected_keys {
            assert!(
                key.starts_with(&listing.prefix),
                "key {key:?} is not covered by prefix {:?}",
                listing.prefix
            );
        }
    }
    Ok(())
}

/// The load-bearing relationship between the two key builders: if the prefix
/// ever stops being a true prefix of the key, every listing returns nothing and
/// the plan resolves silently to zero objects instead of failing.
#[test]
fn the_station_day_prefix_is_a_true_prefix_of_its_object_keys() -> Result<(), Box<dyn Error>> {
    let day = OrdinalDay::parse("2017-010")?;
    for (station, location, channel) in [
        ("GSC", "", "HNZ"),
        ("PASC", "01", "HHZ"),
        ("A", "", "HHE"),
        ("ABCDE", "99", "BHN"),
    ] {
        let key = continuous_waveform_key(station, location, channel, day);
        let prefix = continuous_station_day_prefix(station, day);
        assert!(
            key.starts_with(&prefix),
            "key {key:?} does not start with prefix {prefix:?}"
        );
    }
    assert_eq!(
        continuous_station_day_prefix("GSC", day),
        "continuous_waveforms/2017/2017_010/CIGSC__"
    );
    Ok(())
}

#[test]
fn a_listing_page_parses_keys_sizes_and_etags() -> Result<(), Box<dyn Error>> {
    let xml = listing_xml(
        "continuous_waveforms/2017/2017_010/CIGSC__",
        &[
            (
                "continuous_waveforms/2017/2017_010/CIGSC__HNZ___2017010.ms",
                6_456_320,
            ),
            (
                "continuous_waveforms/2017/2017_010/CIGSC__HHZ___2017010.ms",
                11_744_256,
            ),
        ],
        None,
    );
    let page = parse_listing_page(xml.as_bytes())?;
    assert_eq!(page.bucket, "scedc-pds");
    assert_eq!(
        page.prefix.as_deref(),
        Some("continuous_waveforms/2017/2017_010/CIGSC__")
    );
    assert!(!page.is_truncated);
    assert!(page.next_continuation_token.is_none());
    assert_eq!(page.objects.len(), 2);
    assert_eq!(
        page.objects[0].key,
        "continuous_waveforms/2017/2017_010/CIGSC__HNZ___2017010.ms"
    );
    assert_eq!(page.objects[0].size_bytes, 6_456_320);
    // The ETag arrives quoted in the XML and must be stored unquoted.
    assert_eq!(page.objects[0].etag.as_deref(), Some("etag-6456320"));
    assert_eq!(page.objects[1].size_bytes, 11_744_256);
    Ok(())
}

#[test]
fn a_truncated_page_carries_its_continuation_token() -> Result<(), Box<dyn Error>> {
    let xml = listing_xml(
        "continuous_waveforms/2017/2017_010/CI",
        &[(
            "continuous_waveforms/2017/2017_010/CIGSC__HHZ___2017010.ms",
            11_744_256,
        )],
        Some("opaque-token-value"),
    );
    let page = parse_listing_page(xml.as_bytes())?;
    assert!(page.is_truncated);
    assert_eq!(
        page.next_continuation_token.as_deref(),
        Some("opaque-token-value")
    );
    Ok(())
}

#[test]
fn truncation_without_a_token_is_rejected() -> Result<(), Box<dyn Error>> {
    let xml = listing_xml("prefix/", &[], None).replace(
        "<IsTruncated>false</IsTruncated>",
        "<IsTruncated>true</IsTruncated>",
    );
    let error = require_error(
        parse_listing_page(xml.as_bytes()),
        "a truncated page without a continuation token must fail",
    )?;
    assert!(
        format!("{error:#}").contains("truncation flag and continuation token disagree"),
        "unexpected diagnostic: {error:#}"
    );
    Ok(())
}

#[test]
fn a_response_from_another_bucket_is_rejected() -> Result<(), Box<dyn Error>> {
    let xml = listing_xml("prefix/", &[], None)
        .replace("<Name>scedc-pds</Name>", "<Name>some-other-bucket</Name>");
    let error = require_error(
        parse_listing_page(xml.as_bytes()),
        "a foreign bucket name must fail",
    )?;
    assert!(
        format!("{error:#}").contains("some-other-bucket"),
        "unexpected diagnostic: {error:#}"
    );
    Ok(())
}

/// ADR-0031 §1: a non-CI object carries that network's own DOI and terms. The
/// prefix is the primary filter; this is the check behind it.
#[test]
fn a_foreign_network_object_is_rejected_even_if_listed() -> Result<(), Box<dyn Error>> {
    let plan = plan_listings(&smoke_request()?)?;
    let mut observed = observe_all(&plan.requests);
    observed.push(ListedObject {
        key: "continuous_waveforms/2017/2017_010/AZBZN__BHE___2017010.ms".to_owned(),
        size_bytes: 14_746_112,
        etag: None,
    });
    let error = require_error(
        reconcile(
            &plan,
            &observed,
            "2026-08-16T07:00:00Z",
            AvailabilitySource::S3ListObjectsV2,
        ),
        "an AZ object must not pass reconciliation",
    )?;
    let text = format!("{error:#}");
    assert!(text.contains("\"AZ\""), "unexpected diagnostic: {text}");
    Ok(())
}

#[test]
fn unplanned_ci_objects_are_counted_but_never_admitted() -> Result<(), Box<dyn Error>> {
    let plan = plan_listings(&smoke_request()?)?;
    let mut observed = observe_all(&plan.requests);
    // A station-day prefix legitimately returns every channel family the
    // station recorded, not only the three the plan selected.
    observed.push(ListedObject {
        key: "continuous_waveforms/2017/2017_010/CIGSC__BHZ___2017010.ms".to_owned(),
        size_bytes: 14_746_112,
        etag: None,
    });
    let outcome = reconcile(
        &plan,
        &observed,
        "2026-08-16T07:00:00Z",
        AvailabilitySource::S3ListObjectsV2,
    )?;
    assert_eq!(outcome.unplanned_observed_count, 1);
    assert_eq!(outcome.present_keys.len(), 15);
    assert!(outcome.absent_keys.is_empty());
    let snapshot = outcome
        .snapshot
        .expect("a full observation yields a snapshot");
    assert_eq!(snapshot.objects.len(), 15);
    assert!(
        snapshot
            .objects
            .iter()
            .all(|object| !object.key.contains("BHZ")),
        "an unplanned key reached the snapshot"
    );
    Ok(())
}

#[test]
fn absent_objects_are_reported_rather_than_silently_dropped() -> Result<(), Box<dyn Error>> {
    let plan = plan_listings(&smoke_request()?)?;
    let mut observed = observe_all(&plan.requests);
    let removed = observed.remove(0);
    let outcome = reconcile(
        &plan,
        &observed,
        "2026-08-16T07:00:00Z",
        AvailabilitySource::S3ListObjectsV2,
    )?;
    assert_eq!(outcome.absent_keys, vec![removed.key.clone()]);
    assert_eq!(outcome.present_keys.len(), 14);
    let snapshot = outcome
        .snapshot
        .expect("a partial observation still yields a snapshot");
    assert_eq!(snapshot.objects.len(), 14);

    // A partial snapshot must leave the manifest explicitly not transfer-ready.
    let mut request = smoke_request()?;
    request.availability = Some(snapshot);
    let manifest = build_manifest(request)?;
    assert!(!manifest.projection.transfer_ready);
    assert_eq!(manifest.projection.unresolved_object_count, 1);
    assert_eq!(manifest.projection.resolved_object_count, 14);
    Ok(())
}

#[test]
fn a_total_miss_yields_no_snapshot_rather_than_an_empty_one() -> Result<(), Box<dyn Error>> {
    let plan = plan_listings(&smoke_request()?)?;
    let outcome = reconcile(
        &plan,
        &[],
        "2026-08-16T07:00:00Z",
        AvailabilitySource::S3ListObjectsV2,
    )?;
    assert!(outcome.snapshot.is_none());
    assert_eq!(outcome.absent_keys.len(), 15);
    assert_eq!(outcome.observed_bytes, 0);
    Ok(())
}

#[test]
fn zero_byte_and_conflicting_observations_are_rejected() -> Result<(), Box<dyn Error>> {
    let plan = plan_listings(&smoke_request()?)?;
    let planned = planned_keys(&plan.requests);
    let first = planned
        .iter()
        .next()
        .expect("the smoke plan has planned keys")
        .clone();

    let zero = vec![ListedObject {
        key: first.clone(),
        size_bytes: 0,
        etag: None,
    }];
    let error = require_error(
        reconcile(
            &plan,
            &zero,
            "2026-08-16T07:00:00Z",
            AvailabilitySource::S3ListObjectsV2,
        ),
        "a zero-byte object must fail",
    )?;
    assert!(
        format!("{error:#}").contains("zero-byte"),
        "unexpected diagnostic: {error:#}"
    );

    let conflicting = vec![
        ListedObject {
            key: first.clone(),
            size_bytes: 10,
            etag: None,
        },
        ListedObject {
            key: first,
            size_bytes: 20,
            etag: None,
        },
    ];
    let error = require_error(
        reconcile(
            &plan,
            &conflicting,
            "2026-08-16T07:00:00Z",
            AvailabilitySource::S3ListObjectsV2,
        ),
        "conflicting metadata for one key must fail",
    )?;
    assert!(
        format!("{error:#}").contains("conflicting metadata"),
        "unexpected diagnostic: {error:#}"
    );
    Ok(())
}

/// The end-to-end seam: listings observed from the archive become the manifest's
/// measured byte budget, replacing the projection.
#[test]
fn observed_listings_turn_the_manifest_transfer_ready() -> Result<(), Box<dyn Error>> {
    let plan = plan_listings(&smoke_request()?)?;

    // Route each planned key through an actual parsed listing page, so the
    // parser and the reconciler are exercised together rather than separately.
    let mut observed = Vec::new();
    for listing in &plan.requests {
        let entries = listing
            .expected_keys
            .iter()
            .map(|key| (key.as_str(), 11_744_256_u64))
            .collect::<Vec<_>>();
        let xml = listing_xml(&listing.prefix, &entries, None);
        let page = parse_listing_page(xml.as_bytes())?;
        observed.extend(page.objects);
    }

    let outcome = reconcile(
        &plan,
        &observed,
        "2026-08-16T07:00:00Z",
        AvailabilitySource::S3ListObjectsV2,
    )?;
    assert!(outcome.absent_keys.is_empty());
    assert_eq!(outcome.observed_bytes, 11_744_256 * 15);

    let mut request = smoke_request()?;
    request.availability = Some(
        outcome
            .snapshot
            .expect("a complete observation yields a snapshot"),
    );
    let manifest = build_manifest(request)?;
    assert!(manifest.projection.transfer_ready);
    assert_eq!(manifest.projection.unresolved_object_count, 0);
    assert_eq!(manifest.projection.resolved_transfer_bytes, 11_744_256 * 15);
    assert!(manifest.projection.resolved_transfer_bytes < manifest.limits.max_transfer_bytes);
    assert!(
        manifest
            .objects
            .iter()
            .all(|object| object.size_bytes.is_some() && object.etag.is_some())
    );
    Ok(())
}

/// Sizes and ETags can only come from a listing, so a manifest carrying them
/// must not still report that no network was involved.
#[test]
fn a_listing_derived_manifest_records_that_the_network_was_used() -> Result<(), Box<dyn Error>> {
    let offline = build_manifest(smoke_request()?)?;
    assert!(!offline.network_access_performed);
    assert_eq!(offline.acquisition_mode, "acquire_only_manifest_no_network");

    let plan = plan_listings(&smoke_request()?)?;
    let outcome = reconcile(
        &plan,
        &observe_all(&plan.requests),
        "2026-08-16T07:00:00Z",
        AvailabilitySource::S3ListObjectsV2,
    )?;
    let mut request = smoke_request()?;
    request.availability = Some(outcome.snapshot.expect("snapshot must exist"));
    let derived = build_manifest(request)?;

    assert!(derived.network_access_performed);
    assert_eq!(
        derived.acquisition_mode,
        "acquire_only_manifest_from_metadata_listings"
    );
    // Listings return metadata only; the acquire-only posture is unchanged.
    assert!(!derived.raw_payloads_retained);
    assert!(!derived.warning_capability);
    assert!(derived.qualification.contains("no payload"));
    Ok(())
}

#[test]
fn a_plan_that_already_carries_availability_is_not_replanned() -> Result<(), Box<dyn Error>> {
    let plan = plan_listings(&smoke_request()?)?;
    let outcome = reconcile(
        &plan,
        &observe_all(&plan.requests),
        "2026-08-16T07:00:00Z",
        AvailabilitySource::S3ListObjectsV2,
    )?;
    let mut request = smoke_request()?;
    request.availability = Some(outcome.snapshot.expect("snapshot must exist"));
    let error = require_error(
        plan_listings(&request),
        "replanning listings over an existing snapshot must fail",
    )?;
    assert!(
        format!("{error:#}").contains("no availability snapshot yet"),
        "unexpected diagnostic: {error:#}"
    );
    Ok(())
}

/// At the full Gate A pilot cap the listing plan and the acquisition together
/// consume nearly the whole ADR-0031 allowance of 1,000 remote operations.
#[test]
fn the_gate_a_full_scale_budget_leaves_little_headroom() -> Result<(), Box<dyn Error>> {
    let plan = plan_listings(&gate_a_full_scale_request())?;
    assert_eq!(plan.listing_request_count, 249);
    assert_eq!(plan.planned_object_count, 729);
    assert_eq!(plan.total_remote_operations, 978);
    assert_eq!(plan.max_total_remote_operations, 1_000);
    assert!(plan.total_remote_operations <= plan.max_total_remote_operations);
    Ok(())
}

#[test]
fn every_planned_object_kind_reaches_a_listing_request() -> Result<(), Box<dyn Error>> {
    let plan = plan_listings(&smoke_request()?)?;
    let purposes = plan
        .requests
        .iter()
        .map(|listing| listing.purpose)
        .collect::<BTreeSet<_>>();
    assert_eq!(purposes.len(), 3, "a product kind has no listing coverage");

    let manifest = build_manifest(smoke_request()?)?;
    let kinds = manifest
        .objects
        .iter()
        .map(|object| object.kind)
        .collect::<BTreeSet<_>>();
    assert_eq!(kinds.len(), 3);
    assert!(kinds.contains(&ObjectKind::ContinuousWaveform));
    assert!(kinds.contains(&ObjectKind::StationXml));
    assert!(kinds.contains(&ObjectKind::YearCatalog));
    Ok(())
}
