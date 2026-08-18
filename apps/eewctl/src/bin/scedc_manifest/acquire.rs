//! Manifest-driven acquisition of exact SCEDC object bodies.
//!
//! Every object identity comes from a resolved manifest, never from a
//! hand-written URL. Each body is streamed to a private durable file, hashed
//! while it streams, and checked against the size the availability snapshot
//! measured. A body that does not match is refused rather than promoted.
//!
//! Payloads land outside the repository. Nothing here writes into the working
//! tree, and the receipt records identities and hashes rather than content, so
//! it can be shared while the payloads stay private.

use std::{
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use eew_capture::ImmutableObjectWriter;
use eew_ingest::{
    BoundedHttpsBodySink, BoundedHttpsClient, BoundedHttpsEvidence, BoundedHttpsLimits,
    BoundedHttpsRequest, BoundedHttpsSinkError, sha256_lower_hex, utc_now_rfc3339,
};
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::{
    ACQUISITION_RECEIPT_SCHEMA, MAX_MANIFEST_BYTES, SCEDC_BUCKET, SCEDC_REGION,
    model::{Manifest, ObjectKind, PlannedObject},
    storage::read_bounded,
};

const S3_HOST: &str = "scedc-pds.s3.us-west-2.amazonaws.com";
const USER_AGENT: &str = "seismic-code-scedc-corpus/0.1";
const ACCEPT: &str = "*/*";
const ACCEPT_ENCODING: &str = "identity";
const MAXIMUM_HEADER_BYTES: usize = 65_536;
const MAXIMUM_HEADER_FIELDS: usize = 64;
const CONNECT_TIMEOUT_NS: u64 = 10_000_000_000;
const READ_WRITE_TIMEOUT_NS: u64 = 30_000_000_000;
const REQUEST_DEADLINE_NS: u64 = 600_000_000_000;
const TOTAL_DEADLINE_NS: u64 = 7_200_000_000_000;

/// ADR-0031 caps new requests at two per second.
const MINIMUM_REQUEST_INTERVAL: Duration = Duration::from_millis(500);

/// Hard per-object ceiling, far above any object this corpus plans, so an
/// incorrectly specified manifest cannot start an unbounded transfer.
const MAX_OBJECT_BYTES: usize = 256 * 1_048_576;

const READ_VERIFY_BUFFER_BYTES: usize = 65_536;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AcquisitionStatus {
    /// Body retrieved and promoted during this run.
    Retrieved,
    /// Already present with the exact expected size; re-verified, not refetched.
    AlreadyPresent,
    /// Not attempted because a bound or an earlier stop condition applied.
    Skipped,
    /// Attempted and refused; nothing was promoted.
    Failed,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct AcquiredObject {
    pub(crate) key: String,
    pub(crate) kind: ObjectKind,
    pub(crate) network: String,
    pub(crate) station: Option<String>,
    pub(crate) location: Option<String>,
    pub(crate) channel: Option<String>,
    pub(crate) utc_day: Option<String>,
    pub(crate) status: AcquisitionStatus,
    pub(crate) expected_size_bytes: u64,
    pub(crate) received_size_bytes: Option<u64>,
    pub(crate) content_sha256: Option<String>,
    pub(crate) listing_etag: Option<String>,
    pub(crate) storage_relative_path: String,
    pub(crate) source_terms_id: String,
    pub(crate) evidence_population: String,
    pub(crate) storage_namespace: String,
    pub(crate) acquired_at_utc: Option<String>,
    pub(crate) http_status: Option<u16>,
    pub(crate) transport: Option<BoundedHttpsEvidence>,
    pub(crate) failure: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct AcquisitionReceipt {
    pub(crate) schema_version: &'static str,
    pub(crate) plan_id: String,
    pub(crate) manifest_sha256: String,
    pub(crate) bucket: String,
    pub(crate) region: String,
    pub(crate) host: &'static str,
    pub(crate) acquisition_tool: &'static str,
    pub(crate) started_at_utc: String,
    pub(crate) completed_at_utc: String,
    pub(crate) requested_object_count: usize,
    pub(crate) retrieved_object_count: usize,
    pub(crate) already_present_object_count: usize,
    pub(crate) skipped_object_count: usize,
    pub(crate) failed_object_count: usize,
    pub(crate) transferred_bytes: u64,
    pub(crate) max_transfer_bytes: u64,
    pub(crate) http_request_count: usize,
    pub(crate) objects: Vec<AcquiredObject>,
    pub(crate) stop_reason: Option<String>,
    pub(crate) object_payloads_retained: bool,
    pub(crate) payloads_public_redistribution_authorized: bool,
    pub(crate) warning_capability: bool,
    pub(crate) qualification: &'static str,
}

/// Streams one object body into a durable private file.
struct ObjectFileSink {
    writer: ImmutableObjectWriter,
}

impl BoundedHttpsBodySink for ObjectFileSink {
    fn write_body(&mut self, bytes: &[u8]) -> Result<(), BoundedHttpsSinkError> {
        self.writer
            .write(bytes)
            .map_err(|source| BoundedHttpsSinkError::new(source.to_string()))
    }
}

/// Acquire object bodies named by a resolved manifest.
pub(crate) fn acquire_from_manifest(
    manifest_path: &Path,
    object_directory: &Path,
    maximum_objects: Option<usize>,
    only_kind: Option<ObjectKind>,
) -> Result<Vec<u8>> {
    let manifest_bytes = read_bounded(manifest_path, MAX_MANIFEST_BYTES, "manifest")?;
    let manifest_sha256 = sha256_lower_hex(&manifest_bytes);
    let manifest = serde_json::from_slice::<Manifest>(&manifest_bytes)
        .with_context(|| format!("parse manifest {}", manifest_path.display()))?;

    ensure!(
        manifest.projection.transfer_ready,
        "manifest is not transfer-ready: {} object(s) still have no measured size",
        manifest.projection.unresolved_object_count
    );
    ensure!(
        object_directory.is_dir(),
        "object directory does not exist or is not a directory: {}",
        object_directory.display()
    );
    ensure!(
        !object_directory.starts_with(std::env::current_dir()?.join(".git")),
        "refusing to write payloads inside the repository"
    );

    let selected = manifest
        .objects
        .iter()
        .filter(|object| only_kind.is_none_or(|kind| object.kind == kind))
        .take(maximum_objects.unwrap_or(usize::MAX))
        .collect::<Vec<_>>();
    ensure!(
        !selected.is_empty(),
        "no manifest object matched the request"
    );

    let placements = plan_storage(&selected)?;
    let started_at_utc = utc_now_rfc3339();
    let mut client = ScedcObjectClient::new()?;
    let total_deadline_ns = client
        .transport
        .monotonic_ns()
        .checked_add(TOTAL_DEADLINE_NS)
        .context("acquisition total deadline overflow")?;

    let mut records = Vec::with_capacity(selected.len());
    let mut transferred_bytes = 0_u64;
    let mut http_request_count = 0_usize;
    let mut stop_reason: Option<String> = None;

    for (object, relative) in selected.iter().zip(placements.iter()) {
        if let Some(reason) = &stop_reason {
            records.push(skipped_record(object, relative, reason.clone()));
            continue;
        }
        let expected = object
            .size_bytes
            .context("transfer-ready manifest object has no measured size")?;

        if let Some(existing) = verify_existing(object_directory, relative, expected)? {
            records.push(existing_record(object, relative, expected, existing));
            continue;
        }

        // The byte budget is checked before the request, not after it.
        let projected = transferred_bytes
            .checked_add(expected)
            .context("transferred byte total overflow")?;
        if projected > manifest.limits.max_transfer_bytes {
            stop_reason = Some(format!(
                "stage transfer budget of {} bytes would be exceeded",
                manifest.limits.max_transfer_bytes
            ));
            records.push(skipped_record(
                object,
                relative,
                stop_reason.clone().unwrap_or_default(),
            ));
            continue;
        }

        http_request_count = http_request_count.saturating_add(1);
        match client.acquire(
            object,
            expected,
            object_directory,
            relative,
            total_deadline_ns,
        ) {
            Ok(acquired) => {
                transferred_bytes = projected;
                records.push(acquired);
            }
            Err(error) => {
                let stop = is_stop_condition(&error);
                let detail = format!("{error:#}");
                if stop {
                    stop_reason = Some(format!("provider stop condition: {detail}"));
                }
                records.push(failed_record(object, relative, expected, detail));
            }
        }
    }

    let receipt = AcquisitionReceipt {
        schema_version: ACQUISITION_RECEIPT_SCHEMA,
        plan_id: manifest.plan_id.clone(),
        manifest_sha256,
        bucket: SCEDC_BUCKET.to_owned(),
        region: SCEDC_REGION.to_owned(),
        host: S3_HOST,
        acquisition_tool: concat!("eew-scedc-manifest/", env!("CARGO_PKG_VERSION")),
        started_at_utc,
        completed_at_utc: utc_now_rfc3339(),
        requested_object_count: records.len(),
        retrieved_object_count: count_status(&records, AcquisitionStatus::Retrieved),
        already_present_object_count: count_status(&records, AcquisitionStatus::AlreadyPresent),
        skipped_object_count: count_status(&records, AcquisitionStatus::Skipped),
        failed_object_count: count_status(&records, AcquisitionStatus::Failed),
        transferred_bytes,
        max_transfer_bytes: manifest.limits.max_transfer_bytes,
        http_request_count,
        objects: records,
        stop_reason,
        object_payloads_retained: true,
        payloads_public_redistribution_authorized: false,
        warning_capability: false,
        qualification: concat!(
            "exact object identity, size, and content hash only; miniSEED admission, ",
            "DSP correctness, detector accuracy, and warning capability remain unverified"
        ),
    };
    super::serialize_pretty(&receipt)
}

fn count_status(records: &[AcquiredObject], status: AcquisitionStatus) -> usize {
    records
        .iter()
        .filter(|record| record.status == status)
        .count()
}

/// A response status the provider used to object to the request.
///
/// This is carried as a typed value rather than recovered from a formatted
/// message. Deciding provider policy by substring would let an unrelated error
/// that merely mentions a number change whether the run stops.
#[derive(Debug)]
pub(crate) struct ProviderStatusError {
    key: String,
    status: u16,
}

impl std::fmt::Display for ProviderStatusError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "acquire {} returned HTTP {}",
            self.key, self.status
        )
    }
}

impl std::error::Error for ProviderStatusError {}

/// A provider objection must stop the run rather than be retried.
///
/// 403 withdraws authorization, 429 asks for a lower rate, and 503 says the
/// service is unavailable. Continuing through any of them would keep asking a
/// provider that has already declined.
const fn is_stop_status(status: u16) -> bool {
    matches!(status, 403 | 429 | 503)
}

/// Whether an acquisition error is a typed provider stop condition.
fn is_stop_condition(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<ProviderStatusError>()
        .is_some_and(|status| is_stop_status(status.status))
}

/// Map each object key to a private path, one directory per product kind.
///
/// Basenames are checked for collisions rather than assumed unique, because two
/// distinct keys mapping to one file would silently drop an object.
fn plan_storage(objects: &[&PlannedObject]) -> Result<Vec<PathBuf>> {
    let mut placements = Vec::with_capacity(objects.len());
    let mut seen = std::collections::BTreeSet::new();
    for object in objects {
        let basename = object
            .key
            .rsplit('/')
            .next()
            .filter(|name| !name.is_empty())
            .with_context(|| format!("object key {:?} has no file name", object.key))?;
        ensure!(
            !basename.contains("..") && !basename.contains('\\'),
            "object key {:?} has an unsafe file name",
            object.key
        );
        let relative = PathBuf::from(kind_directory(object.kind)).join(basename);
        ensure!(
            seen.insert(relative.clone()),
            "object keys collide on storage path {}",
            relative.display()
        );
        placements.push(relative);
    }
    Ok(placements)
}

const fn kind_directory(kind: ObjectKind) -> &'static str {
    match kind {
        ObjectKind::ContinuousWaveform => "continuous_waveforms",
        ObjectKind::StationXml => "stationxml",
        ObjectKind::YearCatalog => "catalogs",
    }
}

struct ExistingObject {
    size_bytes: u64,
    content_sha256: String,
}

/// Re-verify an object that is already present instead of refetching it.
///
/// A present file whose size differs from the manifest is an error, not an
/// invitation to overwrite: the local copy may be an earlier revision that
/// something else already depends on.
fn verify_existing(root: &Path, relative: &Path, expected: u64) -> Result<Option<ExistingObject>> {
    let path = root.join(relative);
    let metadata = match fs::metadata(&path) {
        Ok(metadata) => metadata,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(source).with_context(|| format!("inspect existing {}", path.display()));
        }
    };
    ensure!(
        metadata.is_file(),
        "existing corpus path is not a regular file: {}",
        path.display()
    );
    ensure!(
        metadata.len() == expected,
        "existing object {} is {} bytes but the manifest measured {expected}; refusing to replace it",
        path.display(),
        metadata.len()
    );

    let mut file =
        File::open(&path).with_context(|| format!("open existing {}", path.display()))?;
    let mut digest = Sha256::new();
    let mut buffer = vec![0_u8; READ_VERIFY_BUFFER_BYTES];
    let mut total = 0_u64;
    loop {
        let count = file
            .read(&mut buffer)
            .with_context(|| format!("read existing {}", path.display()))?;
        if count == 0 {
            break;
        }
        digest.update(&buffer[..count]);
        total = total.saturating_add(u64::try_from(count).unwrap_or(0));
    }
    ensure!(
        total == expected,
        "existing object {} changed size while being verified",
        path.display()
    );
    Ok(Some(ExistingObject {
        size_bytes: total,
        content_sha256: hex_digest(digest),
    }))
}

fn hex_digest(digest: Sha256) -> String {
    digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

struct ScedcObjectClient {
    transport: BoundedHttpsClient,
    prior_request_started: Option<Instant>,
}

impl ScedcObjectClient {
    fn new() -> Result<Self> {
        Ok(Self {
            transport: BoundedHttpsClient::new()?,
            prior_request_started: None,
        })
    }

    fn wait_for_rate_limit(&mut self) {
        if let Some(previous) = self.prior_request_started {
            let elapsed = previous.elapsed();
            if elapsed < MINIMUM_REQUEST_INTERVAL {
                thread::sleep(MINIMUM_REQUEST_INTERVAL.saturating_sub(elapsed));
            }
        }
        self.prior_request_started = Some(Instant::now());
    }

    fn acquire(
        &mut self,
        object: &PlannedObject,
        expected: u64,
        root: &Path,
        relative: &Path,
        total_deadline_ns: u64,
    ) -> Result<AcquiredObject> {
        ensure!(
            expected <= u64::try_from(MAX_OBJECT_BYTES).unwrap_or(u64::MAX),
            "object {} is larger than the {MAX_OBJECT_BYTES}-byte per-object ceiling",
            object.key
        );
        self.wait_for_rate_limit();

        let request_target = format!("/{}", encode_object_path(&object.key));
        let url = format!("https://{S3_HOST}{request_target}");
        let now = self.transport.monotonic_ns();
        let request_deadline_ns = now
            .checked_add(REQUEST_DEADLINE_NS)
            .context("object request deadline overflow")?
            .min(total_deadline_ns);
        ensure!(
            request_deadline_ns > now,
            "acquisition total deadline expired before {}",
            object.key
        );

        let request = BoundedHttpsRequest {
            host: S3_HOST.to_owned(),
            url,
            request_target,
            user_agent: USER_AGENT.to_owned(),
            accept: ACCEPT.to_owned(),
            accept_encoding: ACCEPT_ENCODING.to_owned(),
            limits: BoundedHttpsLimits {
                maximum_header_bytes: MAXIMUM_HEADER_BYTES,
                maximum_header_fields: MAXIMUM_HEADER_FIELDS,
                maximum_body_bytes: MAX_OBJECT_BYTES,
                connect_timeout_ns: CONNECT_TIMEOUT_NS,
                read_write_timeout_ns: READ_WRITE_TIMEOUT_NS,
                request_deadline_ns,
                total_deadline_ns,
            },
        };

        let directory = root.join(kind_directory(object.kind));
        fs::create_dir_all(&directory)
            .with_context(|| format!("create object directory {}", directory.display()))?;
        let file_name = relative
            .file_name()
            .and_then(|value| value.to_str())
            .context("planned storage path has no file name")?;
        let mut sink = ObjectFileSink {
            writer: ImmutableObjectWriter::create(&directory, file_name)?,
        };

        let attempt = self
            .transport
            .execute_streaming(&request, Some(expected), &mut sink);
        attempt.evidence.validate(&request).map_err(|error| {
            anyhow::anyhow!("validate HTTPS evidence for {}: {error}", object.key)
        })?;
        let transport = attempt.evidence;
        let outcome = attempt.result.map_err(|failure| {
            anyhow::anyhow!(
                "acquire {} failed at {} ({}): {}",
                object.key,
                failure.stage,
                failure.category,
                failure.detail
            )
        })?;

        // Response policy is checked before anything is promoted.
        if outcome.status != 200 {
            return Err(ProviderStatusError {
                key: object.key.clone(),
                status: outcome.status,
            }
            .into());
        }
        ensure!(
            !outcome.location_header_present,
            "object response attempted an HTTP redirect"
        );
        ensure!(
            !outcome.authentication_challenge_present,
            "object response attempted authentication"
        );
        ensure!(
            !outcome.set_cookie_present,
            "object response attempted to set a cookie"
        );
        ensure!(
            !outcome.upgrade_present,
            "object response attempted a protocol upgrade"
        );
        ensure!(
            outcome.content_encoding.is_none(),
            "object response applied a content encoding"
        );
        ensure!(
            outcome.body_bytes_written == expected,
            "object {} delivered {} bytes against a measured {expected}",
            object.key,
            outcome.body_bytes_written
        );

        let _promoted = sink.writer.promote()?;
        Ok(AcquiredObject {
            key: object.key.clone(),
            kind: object.kind,
            network: object.network.clone(),
            station: object.station.clone(),
            location: object.location.clone(),
            channel: object.channel.clone(),
            utc_day: object.utc_day.clone(),
            status: AcquisitionStatus::Retrieved,
            expected_size_bytes: expected,
            received_size_bytes: Some(outcome.body_bytes_written),
            content_sha256: Some(outcome.body_sha256),
            listing_etag: object.etag.clone(),
            storage_relative_path: relative.display().to_string().replace('\\', "/"),
            source_terms_id: object.source_terms_id.clone(),
            evidence_population: object.evidence_population.clone(),
            storage_namespace: object.storage_namespace.clone(),
            acquired_at_utc: Some(utc_now_rfc3339()),
            http_status: Some(outcome.status),
            transport: Some(transport),
            failure: None,
        })
    }
}

/// Percent-encode an S3 key for use as an origin-form path, preserving the
/// separators that give the key its structure.
fn encode_object_path(key: &str) -> String {
    let mut encoded = String::with_capacity(key.len());
    for byte in key.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~' | b'/') {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

fn base_record(
    object: &PlannedObject,
    relative: &Path,
    expected: u64,
    status: AcquisitionStatus,
) -> AcquiredObject {
    AcquiredObject {
        key: object.key.clone(),
        kind: object.kind,
        network: object.network.clone(),
        station: object.station.clone(),
        location: object.location.clone(),
        channel: object.channel.clone(),
        utc_day: object.utc_day.clone(),
        status,
        expected_size_bytes: expected,
        received_size_bytes: None,
        content_sha256: None,
        listing_etag: object.etag.clone(),
        storage_relative_path: relative.display().to_string().replace('\\', "/"),
        source_terms_id: object.source_terms_id.clone(),
        evidence_population: object.evidence_population.clone(),
        storage_namespace: object.storage_namespace.clone(),
        acquired_at_utc: None,
        http_status: None,
        transport: None,
        failure: None,
    }
}

fn existing_record(
    object: &PlannedObject,
    relative: &Path,
    expected: u64,
    existing: ExistingObject,
) -> AcquiredObject {
    let mut record = base_record(
        object,
        relative,
        expected,
        AcquisitionStatus::AlreadyPresent,
    );
    record.received_size_bytes = Some(existing.size_bytes);
    record.content_sha256 = Some(existing.content_sha256);
    record
}

fn skipped_record(object: &PlannedObject, relative: &Path, reason: String) -> AcquiredObject {
    let mut record = base_record(
        object,
        relative,
        object.size_bytes.unwrap_or(0),
        AcquisitionStatus::Skipped,
    );
    record.failure = Some(reason);
    record
}

fn failed_record(
    object: &PlannedObject,
    relative: &Path,
    expected: u64,
    detail: String,
) -> AcquiredObject {
    let mut record = base_record(object, relative, expected, AcquisitionStatus::Failed);
    record.failure = Some(detail);
    record
}

#[cfg(test)]
mod tests {
    use super::{encode_object_path, kind_directory, plan_storage};
    use crate::scedc_manifest::model::ObjectKind;

    #[test]
    fn object_keys_encode_as_safe_origin_form_paths() {
        assert_eq!(
            encode_object_path("continuous_waveforms/2017/2017_010/CIGSC__HNZ___2017010.ms"),
            "continuous_waveforms/2017/2017_010/CIGSC__HNZ___2017010.ms"
        );
        assert_eq!(encode_object_path("a b"), "a%20b");
        assert_eq!(encode_object_path("a?b=c"), "a%3Fb%3Dc");
        assert_eq!(encode_object_path("a#b"), "a%23b");
    }

    #[test]
    fn each_product_kind_stores_under_its_own_directory() {
        assert_eq!(
            kind_directory(ObjectKind::ContinuousWaveform),
            "continuous_waveforms"
        );
        assert_eq!(kind_directory(ObjectKind::StationXml), "stationxml");
        assert_eq!(kind_directory(ObjectKind::YearCatalog), "catalogs");
    }

    #[test]
    fn every_planned_object_gets_a_distinct_storage_path() -> Result<(), Box<dyn std::error::Error>>
    {
        let request = serde_json::from_slice(include_bytes!(
            "../../../../../config/scedc-smoke-plan.example.json"
        ))?;
        let manifest = super::super::planner::build_manifest(request)?;
        let objects = manifest.objects.iter().collect::<Vec<_>>();
        let placements = plan_storage(&objects)?;
        assert_eq!(placements.len(), manifest.objects.len());
        let unique = placements
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len();
        assert_eq!(unique, placements.len());
        Ok(())
    }

    /// Two distinct keys whose basenames collide must fail rather than let one
    /// object silently overwrite the other.
    #[test]
    fn colliding_storage_paths_are_refused() -> Result<(), Box<dyn std::error::Error>> {
        let request = serde_json::from_slice(include_bytes!(
            "../../../../../config/scedc-smoke-plan.example.json"
        ))?;
        let manifest = super::super::planner::build_manifest(request)?;
        let mut objects = manifest.objects.clone();
        assert!(objects.len() >= 2, "fixture must have two objects");
        // Same basename, different key: a different day directory.
        let colliding = objects[0].key.clone();
        objects[1].kind = objects[0].kind;
        objects[1].key = format!(
            "continuous_waveforms/2018/2018_010/{}",
            basename(&colliding)
        );
        let refs = objects.iter().collect::<Vec<_>>();
        assert!(plan_storage(&refs).is_err());
        Ok(())
    }

    fn basename(key: &str) -> &str {
        key.rsplit('/').next().unwrap_or(key)
    }
}

#[cfg(test)]
mod stop_condition_tests {
    use super::{ProviderStatusError, is_stop_condition, is_stop_status};

    fn error(status: u16) -> anyhow::Error {
        ProviderStatusError {
            key: "continuous_waveforms/2017/x.ms".to_owned(),
            status,
        }
        .into()
    }

    #[test]
    fn provider_objections_stop_the_run() {
        for status in [403, 429, 503] {
            assert!(is_stop_status(status));
            assert!(is_stop_condition(&error(status)));
        }
    }

    #[test]
    fn other_statuses_do_not_stop_the_run() {
        for status in [200, 301, 404, 500, 504] {
            assert!(!is_stop_status(status));
            assert!(!is_stop_condition(&error(status)));
        }
    }

    /// The decision must come from the status, not from the message text. An
    /// unrelated failure that merely mentions a number must not halt the run.
    #[test]
    fn an_untyped_error_mentioning_a_status_does_not_stop_the_run() {
        let impostor = anyhow::anyhow!("checksum mismatch after HTTP 403 retry budget exhausted");
        assert!(!is_stop_condition(&impostor));
    }

    /// A typed stop condition must survive the context added on its way up.
    #[test]
    fn context_does_not_hide_the_typed_status() {
        let wrapped = anyhow::Error::from(ProviderStatusError {
            key: "k".to_owned(),
            status: 429,
        })
        .context("acquire object")
        .context("run manifest");
        assert!(is_stop_condition(&wrapped));
    }

    #[test]
    fn the_message_still_names_the_key_and_status() {
        assert_eq!(
            error(503).to_string(),
            "acquire continuous_waveforms/2017/x.ms returned HTTP 503"
        );
    }
}
