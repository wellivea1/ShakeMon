//! Bounded authenticated HTTPS retrieval for SCEDC S3 listing metadata.
//!
//! This module fetches only `ListObjectsV2` XML. It never requests waveform,
//! StationXML, catalog, or phase object bodies. Every request is derived from
//! the deterministic listing plan, rate limited, bounded by monotonic deadlines,
//! verified through platform-trust TLS, and reconciled against the exact planned
//! prefix before any output is promoted.

use std::{
    fs,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use eew_ingest::{
    BoundedHttpsClient, BoundedHttpsEvidence, BoundedHttpsLimits, BoundedHttpsRequest,
    BoundedHttpsResponse, sha256_lower_hex, utc_now_rfc3339,
};
use serde::Serialize;

use super::{
    FETCH_REPORT_SCHEMA, MAX_REQUEST_BYTES, REQUEST_SCHEMA, SCEDC_BUCKET, SCEDC_REGION,
    availability::{
        ListingPage, ListingPlan, ListingPurpose, ListingRequest, MAX_LISTING_RESPONSE_BYTES,
        build_snapshot_report, parse_listing_page, plan_listings,
    },
    model::PlanRequest,
    planner::build_manifest,
    storage::{read_bounded, write_create_new},
};

const S3_HOST: &str = "scedc-pds.s3.us-west-2.amazonaws.com";
const USER_AGENT: &str = "seismic-code-scedc-corpus/0.1";
const ACCEPT: &str = "application/xml";
const ACCEPT_ENCODING: &str = "identity";
const MAXIMUM_HEADER_BYTES: usize = 65_536;
const MAXIMUM_HEADER_FIELDS: usize = 64;
const CONNECT_TIMEOUT_NS: u64 = 10_000_000_000;
const READ_WRITE_TIMEOUT_NS: u64 = 15_000_000_000;
const REQUEST_DEADLINE_NS: u64 = 45_000_000_000;
const TOTAL_DEADLINE_NS: u64 = 1_800_000_000_000;
const MINIMUM_REQUEST_INTERVAL: Duration = Duration::from_millis(500);

const FETCH_REPORT_FILE: &str = "fetch-report.json";
const LISTING_PLAN_FILE: &str = "listing-plan.json";
const SNAPSHOT_REPORT_FILE: &str = "snapshot-report.json";
const RESOLVED_REQUEST_FILE: &str = "resolved-request.json";
const MANIFEST_FILE: &str = "manifest.json";

#[derive(Clone, Debug, Eq, PartialEq)]
struct ListingHttpRequest {
    url: String,
    request_target: String,
}

#[derive(Clone, Debug)]
struct FetchedListing {
    body: Vec<u8>,
    report: ListingPageFetchReport,
}

#[derive(Clone, Debug, Serialize)]
struct ListingPageFetchReport {
    request_index: usize,
    purpose: ListingPurpose,
    prefix: String,
    url: String,
    request_target: String,
    http_status: u16,
    media_type: Option<String>,
    response_body_bytes: usize,
    response_body_sha256: String,
    listed_object_count: usize,
    transport: BoundedHttpsEvidence,
}

#[derive(Clone, Debug, Serialize)]
struct ListingFetchReport {
    schema_version: &'static str,
    plan_id: String,
    bucket: String,
    region: String,
    host: &'static str,
    planned_listing_request_count: usize,
    actual_https_request_count: usize,
    planned_object_count: usize,
    total_remote_operations_after_fetch: usize,
    maximum_total_remote_operations: usize,
    total_http_response_body_bytes: u64,
    retained_listing_response_bodies: bool,
    pages: Vec<ListingPageFetchReport>,
    network_access_performed: bool,
    object_payloads_requested: u64,
    object_payloads_retained: bool,
    redirects_followed: u64,
    retries: u64,
    proxy_used: bool,
    plaintext_fallback: bool,
    warning_capability: bool,
    qualification: &'static str,
}

#[derive(Debug)]
struct FetchOutputs {
    fetch_report: Vec<u8>,
    listing_plan: Vec<u8>,
    snapshot_report: Vec<u8>,
    resolved_request: Vec<u8>,
    manifest: Vec<u8>,
    listing_bodies: Vec<(String, Vec<u8>)>,
}

/// Fetch every exact metadata listing implied by `request_path`, reconcile the
/// responses, and promote one new output directory by rename.
///
/// All network and reconciliation work completes before anything is written.
/// Contents are then assembled in a sibling staging directory and promoted with
/// a single rename, so the final path either does not exist or is complete.
/// Writing into the final path directly would leave a partial directory
/// indistinguishable from a finished observation if the process died mid-write,
/// which no error-path cleanup can prevent.
pub(crate) fn fetch_listings_to_directory(
    request_path: &Path,
    output_directory: &Path,
    retain_listing_bodies: bool,
) -> Result<Vec<u8>> {
    validate_output_directory(output_directory)?;
    let outputs = fetch_outputs(request_path, retain_listing_bodies)?;
    let staging = staging_directory(output_directory)?;

    fs::create_dir(&staging)
        .with_context(|| format!("create fetch staging directory {}", staging.display()))?;
    if let Err(error) = write_outputs(&staging, &outputs) {
        return Err(discard_staging(&staging, error));
    }
    // `rename` onto a path that must not already exist is the promotion step.
    // `validate_output_directory` already required absence, and a late collision
    // surfaces here rather than merging into someone else's directory.
    if let Err(error) = fs::rename(&staging, output_directory) {
        return Err(discard_staging(
            &staging,
            anyhow::Error::new(error).context(format!(
                "promote fetch staging directory to {}",
                output_directory.display()
            )),
        ));
    }
    Ok(outputs.fetch_report)
}

/// A staging path beside the final directory, so promotion is a same-filesystem
/// rename rather than a cross-device copy.
fn staging_directory(output_directory: &Path) -> Result<PathBuf> {
    let file_name = output_directory
        .file_name()
        .and_then(|value| value.to_str())
        .context("output directory name must be valid UTF-8")?;
    let parent = match output_directory.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => PathBuf::from("."),
    };
    Ok(parent.join(format!(".{file_name}.partial-{}", std::process::id())))
}

fn discard_staging(staging: &Path, error: anyhow::Error) -> anyhow::Error {
    match fs::remove_dir_all(staging) {
        Ok(()) => error,
        Err(cleanup_error) => error.context(format!(
            "also failed to remove staging directory {}: {cleanup_error}",
            staging.display()
        )),
    }
}

fn fetch_outputs(request_path: &Path, retain_listing_bodies: bool) -> Result<FetchOutputs> {
    let request_bytes = read_bounded(request_path, MAX_REQUEST_BYTES, "plan request")?;
    let request = serde_json::from_slice::<PlanRequest>(&request_bytes)
        .with_context(|| format!("parse strict plan request {}", request_path.display()))?;
    ensure!(
        request.schema_version == REQUEST_SCHEMA,
        "unsupported request schema {:?}",
        request.schema_version
    );
    let plan = plan_listings(&request)?;
    let listing_plan = serialize_pretty(&plan)?;

    let mut client = ScedcHttpsClient::new()?;
    let total_started = client.monotonic_ns();
    let total_deadline_ns = total_started
        .checked_add(TOTAL_DEADLINE_NS)
        .context("SCEDC listing total deadline overflow")?;

    let mut fetched = Vec::with_capacity(plan.requests.len());
    for (index, listing) in plan.requests.iter().enumerate() {
        fetched.push(client.fetch(index, listing, total_deadline_ns)?);
    }
    ensure!(
        fetched.len() == plan.listing_request_count,
        "fetched {} listing pages for {} planned requests",
        fetched.len(),
        plan.listing_request_count
    );

    let observed_at_utc = utc_now_rfc3339();
    let page_bodies = fetched
        .iter()
        .map(|item| item.body.clone())
        .collect::<Vec<_>>();
    let snapshot = build_snapshot_report(&request, &page_bodies, &observed_at_utc)?;
    let resolved_request = snapshot.request.clone();
    let manifest = build_manifest(resolved_request.clone())?;
    ensure!(
        manifest.network_access_performed,
        "listing-derived manifest did not retain network provenance"
    );

    let report = build_fetch_report(&plan, &fetched, retain_listing_bodies)?;
    let listing_bodies = if retain_listing_bodies {
        fetched
            .iter()
            .enumerate()
            .map(|(index, item)| {
                (
                    format!("listing-{:03}.xml", index.saturating_add(1)),
                    item.body.clone(),
                )
            })
            .collect()
    } else {
        Vec::new()
    };

    Ok(FetchOutputs {
        fetch_report: serialize_pretty(&report)?,
        listing_plan,
        snapshot_report: serialize_pretty(&snapshot)?,
        resolved_request: serialize_pretty(&resolved_request)?,
        manifest: serialize_pretty(&manifest)?,
        listing_bodies,
    })
}

fn write_outputs(directory: &Path, outputs: &FetchOutputs) -> Result<()> {
    write_create_new(&directory.join(FETCH_REPORT_FILE), &outputs.fetch_report)?;
    write_create_new(&directory.join(LISTING_PLAN_FILE), &outputs.listing_plan)?;
    write_create_new(
        &directory.join(SNAPSHOT_REPORT_FILE),
        &outputs.snapshot_report,
    )?;
    write_create_new(
        &directory.join(RESOLVED_REQUEST_FILE),
        &outputs.resolved_request,
    )?;
    write_create_new(&directory.join(MANIFEST_FILE), &outputs.manifest)?;
    for (name, body) in &outputs.listing_bodies {
        write_create_new(&directory.join(name), body)?;
    }
    Ok(())
}

fn validate_output_directory(path: &Path) -> Result<()> {
    ensure!(
        !path.exists(),
        "fetch output directory already exists: {}",
        path.display()
    );
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    ensure!(
        parent.is_dir(),
        "fetch output parent does not exist or is not a directory"
    );
    Ok(())
}

struct ScedcHttpsClient {
    transport: BoundedHttpsClient,
    prior_request_started: Option<Instant>,
}

impl ScedcHttpsClient {
    fn new() -> Result<Self> {
        Ok(Self {
            transport: BoundedHttpsClient::new()?,
            prior_request_started: None,
        })
    }

    fn monotonic_ns(&self) -> u64 {
        self.transport.monotonic_ns()
    }

    fn fetch(
        &mut self,
        request_index: usize,
        listing: &ListingRequest,
        total_deadline_ns: u64,
    ) -> Result<FetchedListing> {
        self.wait_for_rate_limit();
        let specification = listing_http_request(listing)?;
        let now = self.transport.monotonic_ns();
        let request_deadline_ns = now
            .checked_add(REQUEST_DEADLINE_NS)
            .context("SCEDC listing request deadline overflow")?
            .min(total_deadline_ns);
        ensure!(
            request_deadline_ns > now,
            "SCEDC listing total deadline expired before request {}",
            request_index.saturating_add(1)
        );

        let request = BoundedHttpsRequest {
            host: S3_HOST.to_owned(),
            url: specification.url.clone(),
            request_target: specification.request_target.clone(),
            user_agent: USER_AGENT.to_owned(),
            accept: ACCEPT.to_owned(),
            accept_encoding: ACCEPT_ENCODING.to_owned(),
            limits: BoundedHttpsLimits {
                maximum_header_bytes: MAXIMUM_HEADER_BYTES,
                maximum_header_fields: MAXIMUM_HEADER_FIELDS,
                maximum_body_bytes: MAX_LISTING_RESPONSE_BYTES,
                connect_timeout_ns: CONNECT_TIMEOUT_NS,
                read_write_timeout_ns: READ_WRITE_TIMEOUT_NS,
                request_deadline_ns,
                total_deadline_ns,
            },
        };
        let attempt = self.transport.execute(&request);
        attempt.evidence.validate(&request).map_err(|error| {
            anyhow::anyhow!(
                "validate HTTPS evidence for listing {}: {}",
                request_index.saturating_add(1),
                error
            )
        })?;
        let transport = attempt.evidence;
        let response = attempt.result.map_err(|failure| {
            anyhow::anyhow!(
                "SCEDC listing {} failed at {} ({}): {}",
                request_index.saturating_add(1),
                failure.stage,
                failure.category,
                failure.detail
            )
        })?;
        let page = validate_listing_response(listing, &response)?;
        let body_sha256 = sha256_lower_hex(&response.body);
        let response_body_bytes = response.body.len();
        let listed_object_count = page.objects.len();
        let report = ListingPageFetchReport {
            request_index: request_index.saturating_add(1),
            purpose: listing.purpose,
            prefix: listing.prefix.clone(),
            url: specification.url,
            request_target: specification.request_target,
            http_status: response.status,
            media_type: response.media_type.clone(),
            response_body_bytes,
            response_body_sha256: body_sha256,
            listed_object_count,
            transport,
        };
        self.prior_request_started = Some(Instant::now());
        Ok(FetchedListing {
            body: response.body,
            report,
        })
    }

    fn wait_for_rate_limit(&mut self) {
        if let Some(prior) = self.prior_request_started {
            let elapsed = prior.elapsed();
            if elapsed < MINIMUM_REQUEST_INTERVAL {
                thread::sleep(MINIMUM_REQUEST_INTERVAL - elapsed);
            }
        }
        self.prior_request_started = Some(Instant::now());
    }
}

fn listing_http_request(listing: &ListingRequest) -> Result<ListingHttpRequest> {
    ensure!(listing.max_keys > 0, "listing max_keys must be positive");
    let prefix = encode_query_component(&listing.prefix);
    let request_target = format!(
        "/?list-type=2&max-keys={}&prefix={prefix}",
        listing.max_keys
    );
    let url = format!("https://{S3_HOST}{request_target}");
    Ok(ListingHttpRequest {
        url,
        request_target,
    })
}

fn validate_listing_response(
    listing: &ListingRequest,
    response: &BoundedHttpsResponse,
) -> Result<ListingPage> {
    ensure!(
        response.status == 200,
        "SCEDC listing returned HTTP {}",
        response.status
    );
    ensure!(
        !response.location_header_present,
        "SCEDC listing response attempted an HTTP redirect"
    );
    ensure!(
        !response.authentication_challenge_present,
        "SCEDC listing response attempted authentication"
    );
    ensure!(
        !response.set_cookie_present,
        "SCEDC listing response attempted to set a cookie"
    );
    ensure!(
        !response.upgrade_present,
        "SCEDC listing response attempted a protocol upgrade"
    );
    ensure!(
        response.content_encoding.is_none(),
        "SCEDC listing response used unsupported content encoding {:?}",
        response.content_encoding
    );
    if let Some(media_type) = response.media_type.as_deref() {
        let base = media_type
            .split(';')
            .next()
            .map(str::trim)
            .unwrap_or_default();
        ensure!(
            matches!(base, "application/xml" | "text/xml"),
            "SCEDC listing response media type {media_type:?} is not XML"
        );
    }
    let page = parse_listing_page(&response.body)?;
    ensure!(
        page.prefix.as_deref() == Some(listing.prefix.as_str()),
        "SCEDC listing response prefix {:?} does not match planned prefix {:?}",
        page.prefix,
        listing.prefix
    );
    ensure!(
        !page.is_truncated,
        "SCEDC listing response for prefix {:?} was truncated",
        listing.prefix
    );
    Ok(page)
}

fn build_fetch_report(
    plan: &ListingPlan,
    fetched: &[FetchedListing],
    retained_listing_response_bodies: bool,
) -> Result<ListingFetchReport> {
    let actual_https_request_count = fetched.len();
    let total_remote_operations_after_fetch = actual_https_request_count
        .checked_add(plan.planned_object_count)
        .context("actual remote operation count overflow")?;
    ensure!(
        total_remote_operations_after_fetch <= plan.max_total_remote_operations,
        "actual listing requests plus planned object retrievals exceed the stage cap"
    );
    let total_http_response_body_bytes = fetched.iter().try_fold(0_u64, |total, item| {
        total
            .checked_add(
                u64::try_from(item.body.len()).context("listing body length does not fit u64")?,
            )
            .context("listing response byte total overflow")
    })?;
    let redirects_followed = fetched.iter().try_fold(0_u64, |total, item| {
        total
            .checked_add(u64::from(item.report.transport.redirects_followed))
            .context("redirect counter overflow")
    })?;
    let retries = fetched.iter().try_fold(0_u64, |total, item| {
        total
            .checked_add(u64::from(item.report.transport.retries))
            .context("retry counter overflow")
    })?;
    let proxy_used = fetched.iter().any(|item| item.report.transport.proxy_used);
    let plaintext_fallback = fetched
        .iter()
        .any(|item| item.report.transport.plaintext_fallback);
    ensure!(
        redirects_followed == 0,
        "redirect evidence must remain zero"
    );
    ensure!(
        retries == 0,
        "the bounded listing client does not permit retries"
    );
    ensure!(
        !proxy_used,
        "the bounded listing client does not permit proxies"
    );
    ensure!(
        !plaintext_fallback,
        "the bounded listing client does not permit plaintext fallback"
    );

    Ok(ListingFetchReport {
        schema_version: FETCH_REPORT_SCHEMA,
        plan_id: plan.plan_id.clone(),
        bucket: SCEDC_BUCKET.to_owned(),
        region: SCEDC_REGION.to_owned(),
        host: S3_HOST,
        planned_listing_request_count: plan.listing_request_count,
        actual_https_request_count,
        planned_object_count: plan.planned_object_count,
        total_remote_operations_after_fetch,
        maximum_total_remote_operations: plan.max_total_remote_operations,
        total_http_response_body_bytes,
        retained_listing_response_bodies,
        pages: fetched.iter().map(|item| item.report.clone()).collect(),
        network_access_performed: true,
        object_payloads_requested: 0,
        object_payloads_retained: false,
        redirects_followed,
        retries,
        proxy_used,
        plaintext_fallback,
        warning_capability: false,
        qualification: concat!(
            "bounded authenticated HTTPS listing metadata only; no SCEDC object body, ",
            "waveform admission, DSP validation, detector accuracy, or warning qualification"
        ),
    })
}

fn encode_query_component(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            use std::fmt::Write as _;
            let _ignored = write!(&mut encoded, "%{byte:02X}");
        }
    }
    encoded
}

fn serialize_pretty<T: Serialize>(value: &T) -> Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec_pretty(value)?;
    bytes.push(b'\n');
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use eew_ingest::{BoundedHttpBodyFraming, BoundedHttpsResponse};

    use super::{
        ListingHttpRequest, encode_query_component, listing_http_request, validate_listing_response,
    };
    use crate::scedc_manifest::availability::{ListingPurpose, ListingRequest};

    /// The timestamp this command generates must be accepted by the reconciler
    /// it hands the timestamp to.
    ///
    /// These live in different crates, so nothing but this test binds the
    /// producer's format to the consumer's contract. When they disagreed,
    /// `fetch-listings` completed every network request and then failed at
    /// reconciliation, on every run.
    #[test]
    fn the_generated_observation_time_is_accepted_by_the_reconciler() -> Result<(), Box<dyn Error>>
    {
        let observed_at_utc = eew_ingest::utc_now_rfc3339();
        assert_eq!(
            observed_at_utc.len(),
            20,
            "observation time must be second-precision: {observed_at_utc}"
        );
        assert!(
            !observed_at_utc.contains('.'),
            "fractional seconds are rejected downstream: {observed_at_utc}"
        );

        let request = serde_json::from_slice::<crate::scedc_manifest::model::PlanRequest>(
            include_bytes!("../../../../../config/scedc-smoke-plan.example.json"),
        )?;
        let plan = crate::scedc_manifest::availability::plan_listings(&request)?;
        let pages = plan
            .requests
            .iter()
            .map(|listing| {
                let entries = listing
                    .expected_keys
                    .iter()
                    .map(|key| {
                        format!(
                            "  <Contents><Key>{key}</Key><ETag>&quot;e&quot;</ETag>\
                         <Size>1024</Size></Contents>\n"
                        )
                    })
                    .collect::<String>();
                format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
                     <ListBucketResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\">\n\
                     \x20 <Name>scedc-pds</Name>\n\
                     \x20 <Prefix>{}</Prefix>\n\
                     \x20 <IsTruncated>false</IsTruncated>\n\
                     {entries}</ListBucketResult>\n",
                    listing.prefix
                )
                .into_bytes()
            })
            .collect::<Vec<_>>();

        let report = crate::scedc_manifest::availability::build_snapshot_report(
            &request,
            &pages,
            &observed_at_utc,
        )?;
        assert_eq!(report.observed_at_utc, observed_at_utc);
        assert!(report.transfer_ready);
        Ok(())
    }

    fn request() -> ListingRequest {
        ListingRequest {
            purpose: ListingPurpose::ContinuousStationDay,
            prefix: "continuous_waveforms/2017/2017_010/CIPASC_".to_owned(),
            max_keys: 1_000,
            expected_keys: vec![
                "continuous_waveforms/2017/2017_010/CIPASC_HHE00_2017010.ms".to_owned(),
            ],
        }
    }

    fn response(body: Vec<u8>) -> BoundedHttpsResponse {
        BoundedHttpsResponse {
            entity_tag: None,
            status: 200,
            http_version: "HTTP/1.1",
            framing: BoundedHttpBodyFraming::ContentLength(
                u64::try_from(body.len()).unwrap_or(u64::MAX),
            ),
            media_type: Some("application/xml".to_owned()),
            content_encoding: None,
            location_header_present: false,
            authentication_challenge_present: false,
            set_cookie_present: false,
            set_cookie_names: Vec::new(),
            upgrade_present: false,
            declared_content_length: Some(u64::try_from(body.len()).unwrap_or(u64::MAX)),
            header_bytes: 64,
            header_fields: 3,
            body,
        }
    }

    fn listing_xml(prefix: &str) -> Vec<u8> {
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
<ListBucketResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\">\
<Name>scedc-pds</Name><Prefix>{prefix}</Prefix><KeyCount>0</KeyCount>\
<MaxKeys>1000</MaxKeys><IsTruncated>false</IsTruncated></ListBucketResult>"
        )
        .into_bytes()
    }

    #[test]
    fn query_encoding_is_rfc3986_and_stable() {
        assert_eq!(
            encode_query_component("continuous_waveforms/2017/2017_010/CIPASC_"),
            "continuous_waveforms%2F2017%2F2017_010%2FCIPASC_"
        );
    }

    #[test]
    fn listing_request_is_exact_and_https_only() -> Result<(), Box<dyn Error>> {
        let ListingHttpRequest {
            url,
            request_target,
        } = listing_http_request(&request())?;
        assert_eq!(
            request_target,
            "/?list-type=2&max-keys=1000&prefix=continuous_waveforms%2F2017%2F2017_010%2FCIPASC_"
        );
        assert_eq!(
            url,
            "https://scedc-pds.s3.us-west-2.amazonaws.com/?list-type=2&max-keys=1000&prefix=continuous_waveforms%2F2017%2F2017_010%2FCIPASC_"
        );
        Ok(())
    }

    #[test]
    fn response_must_bind_to_the_exact_planned_prefix() -> Result<(), Box<dyn Error>> {
        let listing = request();
        let valid = response(listing_xml(&listing.prefix));
        assert_eq!(
            validate_listing_response(&listing, &valid)?
                .prefix
                .as_deref(),
            Some(listing.prefix.as_str())
        );

        let wrong = response(listing_xml("continuous_waveforms/2017/2017_010/CIGSC__"));
        let error = validate_listing_response(&listing, &wrong)
            .expect_err("a response for another listing must fail");
        assert!(format!("{error:#}").contains("does not match planned prefix"));
        Ok(())
    }

    #[test]
    fn redirect_cookie_auth_upgrade_and_compression_fail_closed() {
        let listing = request();
        for mutate in 0..5 {
            let mut observed = response(listing_xml(&listing.prefix));
            match mutate {
                0 => observed.location_header_present = true,
                1 => observed.set_cookie_present = true,
                2 => observed.authentication_challenge_present = true,
                3 => observed.upgrade_present = true,
                _ => observed.content_encoding = Some("gzip".to_owned()),
            }
            assert!(
                validate_listing_response(&listing, &observed).is_err(),
                "forbidden response property {mutate} passed"
            );
        }
    }

    #[test]
    fn non_success_and_non_xml_responses_fail_closed() {
        let listing = request();
        let mut status = response(listing_xml(&listing.prefix));
        status.status = 503;
        assert!(validate_listing_response(&listing, &status).is_err());

        let mut media = response(listing_xml(&listing.prefix));
        media.media_type = Some("text/html".to_owned());
        assert!(validate_listing_response(&listing, &media).is_err());
    }

    #[test]
    fn truncated_listing_fails_even_with_a_matching_prefix() {
        let listing = request();
        let body = format!(
            "<?xml version=\"1.0\"?><ListBucketResult>\
<Name>scedc-pds</Name><Prefix>{}</Prefix><KeyCount>0</KeyCount>\
<MaxKeys>1000</MaxKeys><IsTruncated>true</IsTruncated>\
<NextContinuationToken>next</NextContinuationToken></ListBucketResult>",
            listing.prefix
        )
        .into_bytes();
        assert!(validate_listing_response(&listing, &response(body)).is_err());
    }
}
