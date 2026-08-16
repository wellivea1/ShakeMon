//! Bounded metadata-only availability planning and reconciliation.
//!
//! ADR-0031 §4 requires the acquire-only manifest to be built from SCEDC
//! station metadata and S3 object listings before any waveform object is
//! downloaded. Until a listing is observed, a manifest carries only projected
//! sizes, so its byte budget is an estimate presented as a gate.
//!
//! This module owns the three parts of closing that gap that do not touch a
//! socket: deriving the exact bounded set of listing requests from a plan,
//! parsing an S3 `ListObjectsV2` response, and reconciling observed objects
//! against planned ones. Retrieval itself is deliberately elsewhere; nothing
//! here opens a connection, so it is fully testable from fixtures.
//!
//! Listings return object metadata only. No object body is retrieved by this
//! path, which is what keeps the acquire-only posture intact while the sizes
//! stop being projections.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, bail, ensure};
use quick_xml::{escape::unescape, events::Event, name::QName, reader::Reader};
use serde::Serialize;

use super::{
    LISTING_SCHEMA, SCEDC_BUCKET, SCEDC_REGION, SNAPSHOT_SCHEMA,
    model::{
        AvailabilitySnapshot, AvailabilitySource, ObjectAvailability, ObjectKind, OrdinalDay,
        PlanRequest, PlanStage,
    },
    planner::{build_manifest, continuous_station_day_prefix},
};

/// S3 caps a single `ListObjectsV2` page at 1000 keys. Requesting exactly that
/// keeps the request count minimal; truncation is still handled rather than
/// assumed away.
pub(crate) const MAX_KEYS_PER_PAGE: u16 = 1_000;

/// A listing response is small structured XML. This bound exists so a hostile
/// or malfunctioning endpoint cannot force unbounded buffering.
pub(crate) const MAX_LISTING_RESPONSE_BYTES: usize = 4 * 1_048_576;

/// Defence in depth against a page that claims far more entries than the
/// requested page size.
const MAX_ENTRIES_PER_PAGE: usize = 4_096;

const MAX_CONTINUATION_TOKEN_BYTES: usize = 4_096;
const MAX_KEY_BYTES: usize = 1_024;
const MAX_ETAG_BYTES: usize = 256;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ListingPurpose {
    ContinuousStationDay,
    StationXml,
    YearCatalog,
}

/// One bounded `ListObjectsV2` request and the planned keys it is expected to
/// resolve.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub(crate) struct ListingRequest {
    pub(crate) purpose: ListingPurpose,
    pub(crate) prefix: String,
    pub(crate) max_keys: u16,
    pub(crate) expected_keys: Vec<String>,
}

/// The complete set of metadata requests a plan implies, with the budget
/// arithmetic that authorises them.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub(crate) struct ListingPlan {
    pub(crate) schema_version: String,
    pub(crate) plan_id: String,
    pub(crate) stage: PlanStage,
    pub(crate) bucket: String,
    pub(crate) region: String,
    pub(crate) requests: Vec<ListingRequest>,
    pub(crate) listing_request_count: usize,
    pub(crate) planned_object_count: usize,
    pub(crate) total_remote_operations: usize,
    pub(crate) max_total_remote_operations: usize,
    pub(crate) payload_bytes_requested: u64,
    pub(crate) acquisition_mode: String,
}

/// One object as reported by S3.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ListedObject {
    pub(crate) key: String,
    pub(crate) size_bytes: u64,
    pub(crate) etag: Option<String>,
}

/// One parsed `ListObjectsV2` page.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ListingPage {
    pub(crate) bucket: String,
    pub(crate) prefix: Option<String>,
    pub(crate) objects: Vec<ListedObject>,
    pub(crate) is_truncated: bool,
    pub(crate) next_continuation_token: Option<String>,
}

/// The result of comparing observed objects against planned ones.
///
/// `snapshot` is `None` when nothing planned was found, because an empty
/// snapshot is not a valid planner input and emitting one would convert a total
/// miss into a silently unresolved plan.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct AvailabilityOutcome {
    pub(crate) snapshot: Option<AvailabilitySnapshot>,
    pub(crate) present_keys: Vec<String>,
    pub(crate) absent_keys: Vec<String>,
    pub(crate) unplanned_observed_count: usize,
    pub(crate) observed_bytes: u64,
}

/// Derive the exact bounded listing requests a plan implies.
///
/// The requests are derived from the deterministic manifest rather than
/// recomputed, so the set of keys that will be looked up cannot drift from the
/// set of keys that will later be acquired.
pub(crate) fn plan_listings(request: &PlanRequest) -> Result<ListingPlan> {
    let manifest = build_manifest(request.clone())?;
    ensure!(
        manifest.request.availability.is_none(),
        "listing plans are built from a request that has no availability snapshot yet"
    );

    let mut continuous: BTreeMap<(String, OrdinalDay), BTreeSet<String>> = BTreeMap::new();
    let mut stationxml: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut catalog: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

    for object in &manifest.objects {
        match object.kind {
            ObjectKind::ContinuousWaveform => {
                let station = object
                    .station
                    .as_deref()
                    .context("continuous object is missing its station")?;
                let day = object
                    .utc_day
                    .as_deref()
                    .context("continuous object is missing its UTC day")?;
                let day = OrdinalDay::parse(day)?;
                continuous
                    .entry((station.to_owned(), day))
                    .or_default()
                    .insert(object.key.clone());
            }
            ObjectKind::StationXml => {
                stationxml
                    .entry(object.key.clone())
                    .or_default()
                    .insert(object.key.clone());
            }
            ObjectKind::YearCatalog => {
                catalog
                    .entry(object.key.clone())
                    .or_default()
                    .insert(object.key.clone());
            }
        }
    }

    let mut requests = Vec::new();
    for ((station, day), expected_keys) in continuous {
        let prefix = continuous_station_day_prefix(&station, day);
        for key in &expected_keys {
            ensure!(
                key.starts_with(&prefix),
                "planned key {key:?} is not covered by its listing prefix {prefix:?}"
            );
        }
        requests.push(ListingRequest {
            purpose: ListingPurpose::ContinuousStationDay,
            prefix,
            max_keys: MAX_KEYS_PER_PAGE,
            expected_keys: expected_keys.into_iter().collect(),
        });
    }
    for (prefix, expected_keys) in stationxml {
        requests.push(ListingRequest {
            purpose: ListingPurpose::StationXml,
            prefix,
            max_keys: MAX_KEYS_PER_PAGE,
            expected_keys: expected_keys.into_iter().collect(),
        });
    }
    for (prefix, expected_keys) in catalog {
        requests.push(ListingRequest {
            purpose: ListingPurpose::YearCatalog,
            prefix,
            max_keys: MAX_KEYS_PER_PAGE,
            expected_keys: expected_keys.into_iter().collect(),
        });
    }
    requests.sort_by(|left, right| left.prefix.cmp(&right.prefix));

    let covered = requests
        .iter()
        .flat_map(|listing| listing.expected_keys.iter())
        .collect::<BTreeSet<_>>();
    ensure!(
        covered.len() == manifest.objects.len(),
        "listing plan covers {} of {} planned objects",
        covered.len(),
        manifest.objects.len()
    );

    let listing_request_count = requests.len();
    let planned_object_count = manifest.objects.len();
    let total_remote_operations = listing_request_count
        .checked_add(planned_object_count)
        .context("total remote operation count overflow")?;
    let max_total_remote_operations = manifest.limits.max_total_objects;

    // ADR-0031 budgets total remote objects *and requests* against one cap, so
    // every listing consumes headroom the acquisition itself will need.
    ensure!(
        total_remote_operations <= max_total_remote_operations,
        "listing plan needs {total_remote_operations} remote operations against a stage cap of \
         {max_total_remote_operations} ({listing_request_count} listings + {planned_object_count} \
         objects)"
    );

    Ok(ListingPlan {
        schema_version: LISTING_SCHEMA.to_owned(),
        plan_id: manifest.plan_id.clone(),
        stage: manifest.stage,
        bucket: SCEDC_BUCKET.to_owned(),
        region: SCEDC_REGION.to_owned(),
        requests,
        listing_request_count,
        planned_object_count,
        total_remote_operations,
        max_total_remote_operations,
        payload_bytes_requested: 0,
        acquisition_mode: "metadata_listing_only_no_payload".to_owned(),
    })
}

/// Parse one bounded `ListObjectsV2` XML response.
pub(crate) fn parse_listing_page(bytes: &[u8]) -> Result<ListingPage> {
    ensure!(
        bytes.len() <= MAX_LISTING_RESPONSE_BYTES,
        "listing response exceeds {MAX_LISTING_RESPONSE_BYTES} bytes"
    );
    let text = std::str::from_utf8(bytes).context("listing response is not UTF-8")?;
    let mut reader = Reader::from_str(text);
    reader.config_mut().trim_text(true);

    let mut path: Vec<String> = Vec::new();
    let mut bucket: Option<String> = None;
    let mut prefix: Option<String> = None;
    let mut is_truncated: Option<bool> = None;
    let mut next_continuation_token: Option<String> = None;
    let mut objects: Vec<ListedObject> = Vec::new();
    let mut current: Option<PartialObject> = None;

    loop {
        match reader.read_event().context("read listing XML event")? {
            Event::Eof => break,
            Event::Start(start) => {
                let name = local_name(start.name())?;
                if name == "Contents" && path.last().map(String::as_str) == Some("ListBucketResult")
                {
                    ensure!(
                        objects.len() < MAX_ENTRIES_PER_PAGE,
                        "listing page exceeds {MAX_ENTRIES_PER_PAGE} entries"
                    );
                    current = Some(PartialObject::default());
                }
                path.push(name);
            }
            Event::End(end) => {
                let name = local_name(end.name())?;
                let opened = path
                    .pop()
                    .context("listing XML closed an unopened element")?;
                ensure!(
                    opened == name,
                    "listing XML element {opened:?} closed as {name:?}"
                );
                if name == "Contents" {
                    let partial = current
                        .take()
                        .context("listing closed an unopened object")?;
                    objects.push(partial.finish()?);
                }
            }
            Event::Text(text) => {
                let Some(element) = path.last().cloned() else {
                    continue;
                };
                let decoded = text.decode().context("decode listing XML text")?;
                let value = unescape(&decoded)
                    .context("unescape listing XML text")?
                    .into_owned();
                if let Some(partial) = current.as_mut() {
                    partial.absorb(&element, &value)?;
                    continue;
                }
                match element.as_str() {
                    "Name" => bucket = Some(value),
                    "Prefix" => prefix = Some(value),
                    "IsTruncated" => is_truncated = Some(parse_boolean(&value)?),
                    "NextContinuationToken" => {
                        ensure!(
                            value.len() <= MAX_CONTINUATION_TOKEN_BYTES,
                            "listing continuation token exceeds its bound"
                        );
                        next_continuation_token = Some(value);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    ensure!(path.is_empty(), "listing XML ended with unclosed elements");
    let bucket = bucket.context("listing response omitted its bucket name")?;
    ensure!(
        bucket == SCEDC_BUCKET,
        "listing response names bucket {bucket:?}, not {SCEDC_BUCKET:?}"
    );
    let is_truncated = is_truncated.context("listing response omitted IsTruncated")?;
    ensure!(
        is_truncated == next_continuation_token.is_some(),
        "listing truncation flag and continuation token disagree"
    );

    Ok(ListingPage {
        bucket,
        prefix,
        objects,
        is_truncated,
        next_continuation_token,
    })
}

/// Compare observed objects against the planned set and build the snapshot the
/// planner consumes.
pub(crate) fn reconcile(
    plan: &ListingPlan,
    observed: &[ListedObject],
    observed_at_utc: &str,
    source: AvailabilitySource,
) -> Result<AvailabilityOutcome> {
    let planned = plan
        .requests
        .iter()
        .flat_map(|listing| listing.expected_keys.iter())
        .map(String::as_str)
        .collect::<BTreeSet<_>>();

    let mut present: BTreeMap<String, ObjectAvailability> = BTreeMap::new();
    let mut unplanned_observed_count = 0_usize;
    for object in observed {
        // Defence in depth behind the network-bearing prefix: an object under
        // the continuous tree whose name does not lead with `CI` belongs to
        // another operator and carries its own attribution obligation.
        if let Some(network) = continuous_object_network(&object.key) {
            ensure!(
                network == "CI",
                "listing returned network {network:?} object {:?}; only CI is planned",
                object.key
            );
        }
        if !planned.contains(object.key.as_str()) {
            unplanned_observed_count = unplanned_observed_count
                .checked_add(1)
                .context("unplanned observation counter overflow")?;
            continue;
        }
        ensure!(
            object.size_bytes > 0,
            "listing reported a zero-byte object {:?}",
            object.key
        );
        if let Some(etag) = &object.etag {
            ensure!(
                !etag.trim().is_empty() && etag.len() <= MAX_ETAG_BYTES,
                "listing reported an out-of-bounds ETag for {:?}",
                object.key
            );
        }
        if let Some(existing) = present.get(&object.key) {
            ensure!(
                existing.size_bytes == object.size_bytes && existing.etag == object.etag,
                "listing reported conflicting metadata for {:?}",
                object.key
            );
            continue;
        }
        present.insert(
            object.key.clone(),
            ObjectAvailability {
                key: object.key.clone(),
                size_bytes: object.size_bytes,
                etag: object.etag.clone(),
            },
        );
    }

    let present_keys = present.keys().cloned().collect::<Vec<_>>();
    let absent_keys = planned
        .iter()
        .filter(|key| !present.contains_key(**key))
        .map(|key| (*key).to_owned())
        .collect::<Vec<_>>();
    let observed_bytes = present
        .values()
        .try_fold(0_u64, |total, object| total.checked_add(object.size_bytes))
        .context("observed byte total overflow")?;

    let snapshot = if present.is_empty() {
        None
    } else {
        Some(AvailabilitySnapshot {
            source,
            observed_at_utc: observed_at_utc.to_owned(),
            objects: present.into_values().collect(),
        })
    };

    Ok(AvailabilityOutcome {
        snapshot,
        present_keys,
        absent_keys,
        unplanned_observed_count,
        observed_bytes,
    })
}

/// The accounting a reconciliation produces, alongside the request that now
/// carries the observed snapshot.
#[derive(Clone, Debug, Serialize)]
pub(crate) struct SnapshotReport {
    pub(crate) schema_version: String,
    pub(crate) plan_id: String,
    pub(crate) stage: PlanStage,
    pub(crate) source: AvailabilitySource,
    pub(crate) observed_at_utc: String,
    pub(crate) listing_pages_read: usize,
    pub(crate) listing_request_count: usize,
    pub(crate) planned_object_count: usize,
    pub(crate) present_object_count: usize,
    pub(crate) absent_object_count: usize,
    pub(crate) unplanned_observed_count: usize,
    pub(crate) observed_bytes: u64,
    pub(crate) max_transfer_bytes: u64,
    pub(crate) transfer_ready: bool,
    pub(crate) absent_keys: Vec<String>,
    pub(crate) request: PlanRequest,
}

/// Reconcile captured listing responses against a plan and produce the request
/// that carries the resulting snapshot.
///
/// This path performs no network access of its own; it consumes listing bodies
/// that were captured elsewhere. That keeps the whole availability pipeline
/// usable and testable before a bounded fetcher exists.
pub(crate) fn build_snapshot_report(
    request: &PlanRequest,
    pages: &[Vec<u8>],
    observed_at_utc: &str,
) -> Result<SnapshotReport> {
    ensure!(!pages.is_empty(), "at least one listing page is required");
    let plan = plan_listings(request)?;

    let mut observed = Vec::new();
    for (index, bytes) in pages.iter().enumerate() {
        let page = parse_listing_page(bytes)
            .with_context(|| format!("parse listing page {}", index.saturating_add(1)))?;
        // A station-day prefix returns far fewer than one page of keys, so
        // truncation means the prefix or the archive layout is not what this
        // plan assumes. Stitching pages blindly here would under-report
        // availability and silently shrink the corpus.
        ensure!(
            !page.is_truncated,
            "listing page {} is truncated; supply complete listings for prefix {:?}",
            index.saturating_add(1),
            page.prefix.as_deref().unwrap_or("<none>")
        );
        observed.extend(page.objects);
    }

    let outcome = reconcile(
        &plan,
        &observed,
        observed_at_utc,
        AvailabilitySource::S3ListObjectsV2,
    )?;

    let mut resolved = request.clone();
    resolved.availability = outcome.snapshot.clone();
    // Rebuilding here is what enforces the ADR-0031 budgets against measured
    // sizes rather than projected ones.
    let manifest = build_manifest(resolved.clone())?;

    Ok(SnapshotReport {
        schema_version: SNAPSHOT_SCHEMA.to_owned(),
        plan_id: manifest.plan_id.clone(),
        stage: manifest.stage,
        source: AvailabilitySource::S3ListObjectsV2,
        observed_at_utc: observed_at_utc.to_owned(),
        listing_pages_read: pages.len(),
        listing_request_count: plan.listing_request_count,
        planned_object_count: plan.planned_object_count,
        present_object_count: outcome.present_keys.len(),
        absent_object_count: outcome.absent_keys.len(),
        unplanned_observed_count: outcome.unplanned_observed_count,
        observed_bytes: outcome.observed_bytes,
        max_transfer_bytes: manifest.limits.max_transfer_bytes,
        transfer_ready: manifest.projection.transfer_ready,
        absent_keys: outcome.absent_keys,
        request: manifest.request,
    })
}

/// The network code of a continuous-waveform object, which leads its name.
///
/// Returns `None` for products outside the continuous tree, where the key
/// carries no network field at all.
fn continuous_object_network(key: &str) -> Option<&str> {
    let name = key.strip_prefix("continuous_waveforms/")?;
    let basename = name.rsplit('/').next()?;
    basename.get(..2)
}

#[derive(Default)]
struct PartialObject {
    key: Option<String>,
    size_bytes: Option<u64>,
    etag: Option<String>,
}

impl PartialObject {
    fn absorb(&mut self, element: &str, value: &str) -> Result<()> {
        match element {
            "Key" => {
                ensure!(
                    !value.is_empty() && value.len() <= MAX_KEY_BYTES,
                    "listing key length is outside 1..={MAX_KEY_BYTES}"
                );
                self.key = Some(value.to_owned());
            }
            "Size" => {
                self.size_bytes = Some(
                    value
                        .parse::<u64>()
                        .with_context(|| format!("parse listing size {value:?}"))?,
                );
            }
            "ETag" => {
                let trimmed = value.trim_matches('"');
                if !trimmed.is_empty() {
                    ensure!(
                        trimmed.len() <= MAX_ETAG_BYTES,
                        "listing ETag exceeds {MAX_ETAG_BYTES} bytes"
                    );
                    self.etag = Some(trimmed.to_owned());
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn finish(self) -> Result<ListedObject> {
        Ok(ListedObject {
            key: self.key.context("listing entry omitted its key")?,
            size_bytes: self.size_bytes.context("listing entry omitted its size")?,
            etag: self.etag,
        })
    }
}

fn local_name(name: QName<'_>) -> Result<String> {
    let local = name.local_name();
    let text =
        std::str::from_utf8(local.as_ref()).context("listing XML element name is not UTF-8")?;
    Ok(text.to_owned())
}

fn parse_boolean(value: &str) -> Result<bool> {
    match value {
        "true" => Ok(true),
        "false" => Ok(false),
        other => bail!("listing boolean {other:?} is not `true` or `false`"),
    }
}
