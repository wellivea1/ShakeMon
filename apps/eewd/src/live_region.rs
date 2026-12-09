//! Default live region setup (ADR-0115 steps 3 and 5, ADR-0116, ADR-0117).
//!
//! `prepare` fetches the region's station metadata once from the provider's
//! FDSN station service, admits and pins it, and writes everything a rolling,
//! serving daemon needs: one profile per station that has all three HN
//! accelerometer components, the regional descriptor with a shaking grid and
//! an experimental site policy, and the rolling configuration that follows the
//! user's saved site. `write` is the network-free part, so tests can use
//! authored StationXML.
//!
//! The defaults are experimental and unselected: no accuracy is claimed. The
//! site policy issues at a PGA of 0.39 m/s² (about the onset of MMI V in the
//! Wald et al. 1999 PGA ranges) and retains above 0.30 m/s². Station
//! diagnostics are off and the journal is compact; runs last five minutes,
//! the development capture cap, and the last six are kept.

mod installed;
mod station_sources;
pub use installed::{open_installed, prepare_installed};

use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use eew_domain::{
    EndpointId, ProviderId, ServerReceiptTimestamp, TransportSessionId, UtcTimestamp,
};
use eew_ingest::{
    BoundedHttpsClient, BoundedHttpsLimits, BoundedHttpsRequest, StationXmlAdmissionProfile,
    StationXmlLimits, StationXmlSnapshotProvenance, admit_stationxml,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// One region's live defaults.
#[derive(Clone, Copy, Debug)]
pub struct Region {
    pub id: &'static str,
    pub network: &'static str,
    pub stations: &'static [&'static str],
    /// West, south, east, north.
    pub extent: [f64; 4],
    /// SEED location code of the selected channels; empty for blank.
    pub location: &'static str,
    /// Band and instrument codes of the selected channels, such as "HN".
    pub channels: &'static str,
    pub seedlink_host: &'static str,
    pub seedlink_port: u16,
    /// "tls" or "plaintext".
    pub security: &'static str,
    pub metadata_host: &'static str,
    /// How the provider's StationXML is admitted.
    pub admission: StationXmlAdmissionProfile,
    pub source_terms_id: &'static str,
    pub rights_reference: &'static str,
}

/// Southern California: the CI stations EarthScope streamed in real time
/// inside the region on 2026-12-01 (claude-live-sources-inventory-20261201).
pub const SOUTHERN_CALIFORNIA: Region = Region {
    id: "southern-california",
    network: "CI",
    stations: eew_core::station_coverage::INSTALLED_CI_STATIONS,
    extent: [-121.2, 31.55, -115.1, 36.4],
    location: "",
    channels: "HN",
    seedlink_host: "rtserve.earthscope.org",
    seedlink_port: 18500,
    security: "tls",
    metadata_host: "service.earthscope.org",
    // EarthScope documents carry its station network annotation.
    admission: StationXmlAdmissionProfile::ProviderV5,
    source_terms_id: "earthscope-public-seedlink-20261201",
    rights_reference: "Public CI waveforms via EarthScope SeedLink \
        https://docs.earthscope.org/service/seedlink/ ; terms \
        https://www.earthscope.org/terms-of-service/ ; Caltech/USGS Southern California Seismic \
        Network https://doi.org/10.7914/SN/CI ; SCEDC https://doi.org/10.7909/C3WD3xH1",
};

/// The regions with a default live setup.
pub fn region(id: &str) -> Option<&'static Region> {
    [&SOUTHERN_CALIFORNIA]
        .into_iter()
        .find(|region| region.id == id)
}

const COMPONENTS: [&str; 3] = ["E", "N", "Z"];
const GRID_SPACING_DEG: f64 = 0.2;
/// Installed triplets close a window as soon as all three components cover
/// it contiguously within their timing precision. The exact-phase release
/// held every window across a record join that was off by a microsecond or
/// two until its deadline: 11% of joins and 8-9% of windows live on
/// 2026-12-04, up to half the joins at some stations.
const TRIPLET_RELEASE: &str = "precision_aligned_triplet_or_deadline";
/// The longest wait that release allows (`TripletRelease::maximum_wait_nanos`).
const TRIPLET_WAIT_NANOS: u64 = 15_000_000_000;
const _: () = assert!(
    TRIPLET_WAIT_NANOS
        == eew_core::TripletRelease::PrecisionAlignedTripletOrDeadline.maximum_wait_nanos()
);
/// Quiet HN SeedLink packets span ~6-7 s and three-component triplets can
/// stagger up to `TRIPLET_WAIT_NANOS` (15 s). A 25 s ceiling keeps live cells
/// supported between normal packets while remaining 5 s below the 30 s
/// per-station motion lease (`motion::LEASE_NANOS`).
pub(super) const LIVE_MAXIMUM_DATA_AGE_NANOS: i64 = 25_000_000_000;
pub(super) const LIVE_POLICY_MAXIMUM_LEASE_NANOS: u64 = 25_000_000_000;
/// Newer datalogger filters in the default network need one to three more
/// samples of equalization delay than the fixed seven-sample /5 correction
/// allows; /7 searches that registered ladder with unchanged limits.
const TRIPLET_RESPONSE: eew_backend::live_station::RecordedTripletResponse =
    eew_backend::live_station::RecordedTripletResponse::CompensatedDelaySearchV7;
// Development capture caps a run at 300 s, 4096 records and 8192 files.
const RUN_MILLIS: u64 = 300_000;
// A five-minute run of 44 stations keeps about 160-300 MB on disk.
const RETAINED_RUNS: u64 = 6;
/// Sealed journal epochs a run may use; each holds about three minutes.
const JOURNAL_EPOCHS: u64 = 8;
/// Each observed-policy cut retains the grid it evaluated: about 277 KB live on
/// 2026-12-03 and 316 KB on 2026-12-04. A publication epoch holds 64 MiB and its
/// writer keeps 4 MiB free, so 200-cut epochs ran out at cut 199 and stopped the
/// site's alert status for the rest of each run. 90 cuts leave room for cuts of
/// about 700 KB, and 16 epochs hold 1440 cuts, over twice a 300 s run of
/// half-second grids.
const POLICY_CUTS_PER_EPOCH: u16 = 90;
const POLICY_EPOCHS: u8 = 16;
/// The journal segment size the daemon is started with (`--regional-journal-segment-bytes`).
pub const JOURNAL_SEGMENT_BYTES: usize = 8 * 1024 * 1024;
// One grant admits up to 4,096 records. Scanning only the current 64-record
// directory keeps the verified per-write storage accounting bounded as it fills.
const CAPTURE_EPOCH_RECORDS: u32 = 64;
const CAPTURE_EPOCHS: u32 = 64;
const MAX_STATIONXML_BYTES: usize = 16 * 1024 * 1024;

/// What `prepare` and `write` produced.
#[derive(Debug)]
pub struct Prepared {
    pub descriptor: PathBuf,
    pub rolling: PathBuf,
    /// Stations with all three components in the admitted metadata.
    pub stations: Vec<String>,
    /// Stations left out because a component was missing.
    pub skipped: Vec<String>,
}

fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn toml_path(path: &Path) -> Result<String> {
    let text = path
        .to_str()
        .context("live paths must be UTF-8")?
        .replace('\\', "/");
    ensure!(
        !text.contains('"'),
        "live paths must not contain quotation marks"
    );
    Ok(text)
}

/// The FDSN station request for the region's channels at response level.
pub fn metadata_target(region: &Region, start: &str) -> String {
    let location = if region.location.is_empty() {
        "--"
    } else {
        region.location
    };
    let channels = COMPONENTS.map(|component| format!("{}{component}", region.channels));
    format!(
        "/fdsnws/station/1/query?net={}&sta={}&loc={location}&cha={}&starttime={start}\
         &level=response&includerestricted=false&format=xml&nodata=204",
        region.network,
        region.stations.join(","),
        channels.join(",")
    )
}

/// The canonical source of one component, as admitted metadata names it.
fn canonical(region: &Region, station: &str, component: &str) -> String {
    let mut codes = region.channels.chars();
    let band = codes.next().unwrap_or('H');
    let instrument = codes.next().unwrap_or('N');
    format!(
        "FDSN:{}_{station}_{}_{band}_{instrument}_{component}",
        region.network, region.location
    )
}

fn profile(region: &Region, station: &str, data: &Path) -> Result<String> {
    let user_agent = format!("ShakeMon/{}", env!("CARGO_PKG_VERSION"));
    Ok(format!(
        r#"# ShakeMon default live profile ({id}); written by eewd --prepare-live-region.
schema_version = 4

[runtime]
channel_capacity = 48

[capture]
max_payload_bytes = 4096

[capture.run_safety]
max_duration_millis = {RUN_MILLIS}
capacity_check_interval_millis = 5000
max_records = 4096
max_original_payload_bytes = 16777216
max_finalized_bytes = 67108864
max_temporary_bytes = 1048576
max_file_count = 8192
max_staging_bytes = 1048576
warning_free_bytes = 2147483648
stop_free_bytes = 1073741824
reserved_operator_bytes = 536870912

[capture.data_directory]
kind = "absolute"
path = "{data}"

[capture.integration]
mode = "development_serial"
source_terms_id = "{terms}"
rights_reference = "{rights}"
retention_days = 1

[provider]
enabled = true
id = "earthscope-seedlink"

[provider.seedlink]
host = "{host}"
port = {port}
protocol = "v4"
user_agent = "{user_agent}"
security = "{security}"
network = "{network}"
station = "{station}"
selectors = [{selectors}]
connection_timeout_ms = 10000
# 44 pooled stations need ~224 sequential SeedLink v4 round trips; 45 s covers up to ~200 ms RTT.
negotiation_timeout_ms = 45000
frame_timeout_ms = 30000
max_v4_payload_bytes = 1024
max_frame_bytes = 1296
reconnect_initial_ms = 1000
reconnect_maximum_ms = 30000
# Development allows three retries; a longer outage ends the run and the
# rolling supervisor starts a successor after its back-off.
reconnect_maximum_attempts = 3

[live_stationxml]
enabled = false
"#,
        id = region.id,
        data = toml_path(data)?,
        terms = region.source_terms_id,
        rights = region.rights_reference,
        host = region.seedlink_host,
        port = region.seedlink_port,
        security = region.security,
        network = region.network,
        selectors = COMPONENTS
            .map(|component| format!("\"{}_{}{component}.D\"", region.location, region.channels))
            .join(", "),
    ))
}

fn grid(region: &Region) -> Value {
    let [west, south, east, north] = region.extent;
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a region extent over 0.2 degree spacing is a few dozen cells"
    )]
    let cells = |span: f64| ((span / GRID_SPACING_DEG).ceil() as u32) + 1;
    json!({
        "grid": {"grid_id": format!("{}.0p2deg", region.id), "crs": "EPSG:4326",
            "rows": cells(north - south), "columns": cells(east - west),
            "min_latitude_deg": south, "max_latitude_deg": north,
            "min_longitude_deg": west, "max_longitude_deg": east},
        "radius_km": 40.0, "decay_exponent": 1.0, "extrapolation_radius_km": 15.0,
        "maximum_data_age_nanos": LIVE_MAXIMUM_DATA_AGE_NANOS
    })
}

fn policy(region: &Region) -> Value {
    let [west, south, east, north] = region.extent;
    // A placeholder site; each run replaces it with the user's saved site.
    let time = "2026-12-01T00:00:00Z";
    json!({
        "site": {"schema_version": eew_protocol::MONITORED_SITE_STATE_SCHEMA,
            "site_id": format!("{}.placeholder", region.id), "revision": 1,
            "label": "Region placeholder", "latitude_degrees": f64::midpoint(south, north),
            "longitude_degrees": f64::midpoint(west, east), "horizontal_uncertainty_metres": 0.0,
            "location_source": "manual", "acquired_utc": time, "persistence": "session_only",
            "privacy": "private_local_exact", "active": true, "created_utc": time,
            "updated_utc": time},
        "policy": {"profiles": [{"policy_id": eew_backend::site::policy::current::INSTALLED_OBSERVED_PROFILE, "policy_class": "human",
            "measure": "pga", "rule": {"kind": "observed_finite_window"},
            "levels": [{"ordinal": 1, "issue_score": 0.39, "retain_score": 0.30}],
            "maximum_lease_nanos": LIVE_POLICY_MAXIMUM_LEASE_NANOS}]},
        "evidence_class": "component_only"
    })
}

fn pin(path: &Path, bytes: &[u8], authority: &str) -> Result<Value> {
    fs::write(path, bytes)?;
    Ok(json!({"path": path, "sha256": sha256(bytes), "authority": authority}))
}

/// Writes the region's live setup under `root` from admitted StationXML.
/// Nothing here contacts a provider.
pub fn write(
    region: &Region,
    root: &Path,
    stationxml: &[u8],
    retrieved_unix_nanos: i64,
    session: &str,
    source_url: &str,
) -> Result<Prepared> {
    write_with_rolling_root(
        region,
        root,
        &root.join("rolling"),
        &Metadata::primary(
            region,
            stationxml,
            retrieved_unix_nanos,
            session,
            source_url,
        ),
    )
}

struct Metadata<'a> {
    bytes: &'a [u8],
    retrieved_unix_nanos: i64,
    session: &'a str,
    source_url: &'a str,
    provider: &'static str,
    endpoint: &'static str,
    admission: StationXmlAdmissionProfile,
}

impl<'a> Metadata<'a> {
    fn primary(
        region: &Region,
        bytes: &'a [u8],
        retrieved_unix_nanos: i64,
        session: &'a str,
        source_url: &'a str,
    ) -> Self {
        Self {
            bytes,
            retrieved_unix_nanos,
            session,
            source_url,
            provider: "earthscope-station",
            endpoint: "earthscope-fdsnws-station-1",
            admission: region.admission,
        }
    }
}

struct Channels {
    stations: Vec<&'static str>,
    skipped: Vec<&'static str>,
    parser_identity: String,
}

fn admit_region(region: &Region, metadata: &Metadata<'_>) -> Result<Channels> {
    let Metadata {
        bytes: stationxml,
        retrieved_unix_nanos,
        session,
        source_url,
        ..
    } = *metadata;
    let retrieved =
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(retrieved_unix_nanos)?);
    let provenance = StationXmlSnapshotProvenance::new(
        ProviderId::new(metadata.provider)?,
        EndpointId::new(metadata.endpoint)?,
        TransportSessionId::new(session)?,
        retrieved,
        source_url.to_owned(),
    )?
    .with_admission_profile(metadata.admission);
    let parser_identity = provenance.parser_identity().to_owned();
    let admitted = admit_stationxml(stationxml, provenance, StationXmlLimits::default())
        .context("the region's station metadata was not admitted")?;
    let now = retrieved.utc();
    let (stations, skipped): (Vec<&str>, Vec<&str>) =
        region.stations.iter().copied().partition(|station| {
            COMPONENTS.iter().all(|component| {
                admitted
                    .catalog()
                    .resolve(&canonical(region, station, component), now)
                    .is_some()
            })
        });
    ensure!(
        !stations.is_empty(),
        "no {} station has all three {} components in the fetched metadata",
        region.id,
        region.channels
    );

    Ok(Channels {
        stations,
        skipped,
        parser_identity,
    })
}

fn write_with_rolling_root(
    region: &Region,
    root: &Path,
    rolling_root: &Path,
    metadata: &Metadata<'_>,
) -> Result<Prepared> {
    ensure!(root.is_absolute(), "the live root must be an absolute path");
    let Channels {
        stations,
        skipped,
        parser_identity,
    } = admit_region(region, metadata).map_err(station_sources::Rejected)?;
    let Metadata {
        bytes: stationxml,
        retrieved_unix_nanos,
        session,
        source_url,
        ..
    } = *metadata;

    let base = root.join("base");
    fs::create_dir_all(&base)?;
    fs::create_dir_all(root.join("data"))?;
    let metadata_path = base.join("stations.xml");
    fs::write(&metadata_path, stationxml)?;
    let mut profiles = Vec::new();
    for station in &stations {
        let text = profile(region, station, &root.join("data").join(station))?;
        let path = base.join(format!("profile-{station}.toml"));
        fs::write(&path, &text)?;
        profiles.push(json!({"path": path, "sha256": sha256(text.as_bytes())}));
    }
    let mut grid = pin(
        &base.join("grid.json"),
        &serde_json::to_vec_pretty(&grid(region))?,
        &format!("shakemon.live.{}", region.id),
    )?;
    // Each projection compares every cell with each station's PGA and PGV
    // inputs, twice.
    grid["maximum_cell_comparisons"] = json!(
        grid_cells(region)
            .saturating_mul(u64::try_from(stations.len())?)
            .saturating_mul(4)
    );
    let policy = pin(
        &base.join("policy.json"),
        &serde_json::to_vec_pretty(&policy(region))?,
        &format!("shakemon.live.{}", region.id),
    )?;
    let mut descriptor = json!({
        "schema_version": "eew.development-regional/1",
        "format": "mini_seed2",
        "connections": [{"id": "earthscope", "profiles": profiles}],
        "stations": stations.iter().map(|station| json!({"network": region.network,
            "station": station, "selected_connection": "earthscope"})).collect::<Vec<_>>(),
        "metadata": [{"path": metadata_path, "sha256": sha256(stationxml),
            "provider_id": metadata.provider, "endpoint_id": metadata.endpoint,
            "session_id": session, "retrieved_at": retrieved_unix_nanos,
            "source_url": source_url, "parser_identity": parser_identity}],
        "metadata_rights_reference": region.rights_reference,
        "station_queue_capacity": 48,
        "verified_station_assembly": {"release": TRIPLET_RELEASE,
            "maximum_wait_nanos": eew_core::MAX_COMPONENT_REORDER_WINDOW_NANOS,
            "triplets": stations.iter().map(|station| json!({
                "sources": COMPONENTS.map(|component| canonical(region, station, component)),
                "response_profile": TRIPLET_RESPONSE,
                "maximum_wait_nanos": TRIPLET_WAIT_NANOS})).collect::<Vec<_>>()},
        "verified_station_response_preparation_utc_nanos": retrieved_unix_nanos,
        "verified_station_diagnostics": false,
        // Measured live on 2026-12-03: 44 stations write about 3 MB/s of
        // journal, mostly repeated observation evidence. The compact gzip
        // journal stores the repeats once and rotates sealed epochs, each
        // with its own budget; a run needs `--regional-checkpoint` and
        // `--regional-journal-segment-bytes`.
        "verified_journal_encoding": "gzip_compact_epoch",
        "verified_journal_maximum_epochs": JOURNAL_EPOCHS,
        "verified_direct_motion_journal_maximum_epochs": JOURNAL_EPOCHS,
        // One projection per batch fell behind with 44 stations; collect
        // batches for half a second per projection instead.
        "verified_direct_motion_interval_millis": 500,
        "verified_observed_policy_publication_epochs": policy_publication_epochs(),
        "verified_direct_motion": grid,
        "verified_observed_policy": policy,
    });
    if region.id == SOUTHERN_CALIFORNIA.id {
        set_installed_intake(&mut descriptor);
    }
    let descriptor_path = base.join("regional.json");
    fs::write(&descriptor_path, serde_json::to_vec_pretty(&descriptor)?)?;
    let rolling_path = root.join("rolling.json");
    fs::write(
        &rolling_path,
        serde_json::to_vec_pretty(&json!({"root": rolling_root,
            "public_source_terms": [region.source_terms_id],
            "retained_runs": RETAINED_RUNS, "failure_backoff_millis": 30_000,
            "follow_saved_site": true, "minimum_site_rotation_millis": 60_000}))?,
    )?;
    Ok(Prepared {
        descriptor: descriptor_path,
        rolling: rolling_path,
        stations: stations
            .iter()
            .map(|station| (*station).to_owned())
            .collect(),
        skipped: skipped
            .iter()
            .map(|station| (*station).to_owned())
            .collect(),
    })
}

fn set_installed_intake(descriptor: &mut Value) -> bool {
    let waits_changed = set_installed_triplets(descriptor) | set_policy_epochs(descriptor);
    let epochs =
        json!({"records_per_epoch": CAPTURE_EPOCH_RECORDS, "maximum_epochs": CAPTURE_EPOCHS});
    if descriptor["verified_buffered_capture"] == true
        && descriptor["verified_raw_capture_epochs"] == epochs
    {
        return waits_changed;
    }
    descriptor["verified_buffered_capture"] = json!(true);
    descriptor["verified_raw_capture_epochs"] = epochs;
    true
}

/// Quiet HN records span about 6-7 s, so a station's three components finish
/// up to 6.8 s apart (live, 2026-12-04). The shared 5 s wait released 30% of
/// windows with two components, which leaves no PGA and resets the motion
/// filters. The shared wait stops at 5 s; each declared triplet selects the
/// complete-triplet release's ceiling. At 8 s, windows whose last component
/// was processed later still closed short and restarted the 30 s correction
/// warm-up; the longest completion seen was 13.3 s, so the ceiling is now
/// 15 s. A cached triplet with another wait is rewritten to this one, and a
/// cached exact-phase release to [`TRIPLET_RELEASE`]. Older caches list each
/// triplet as a bare source array, which keeps the shared wait. Each triplet also
/// selects the installed response generation; older caches used the /5
/// default, which refuses most of the default network's newer dataloggers.
fn set_installed_triplets(descriptor: &mut Value) -> bool {
    let assembly = &mut descriptor["verified_station_assembly"];
    let mut changed = false;
    if assembly["release"] == "complete_triplet_or_deadline" {
        assembly["release"] = json!(TRIPLET_RELEASE);
        changed = true;
    } else if assembly["release"] != TRIPLET_RELEASE {
        return false;
    }
    let Some(triplets) = assembly["triplets"].as_array_mut() else {
        return false;
    };
    for triplet in triplets {
        if triplet.is_array() {
            *triplet = json!({"sources": triplet.take()});
        }
        if triplet["maximum_wait_nanos"] != TRIPLET_WAIT_NANOS {
            triplet["maximum_wait_nanos"] = json!(TRIPLET_WAIT_NANOS);
            changed = true;
        }
        if triplet["response_profile"] != json!(TRIPLET_RESPONSE) {
            triplet["response_profile"] = json!(TRIPLET_RESPONSE);
            changed = true;
        }
    }
    changed
}

fn policy_publication_epochs() -> Value {
    json!({"maximum_epochs": POLICY_EPOCHS, "cuts_per_epoch": POLICY_CUTS_PER_EPOCH})
}

/// Older caches keep 200 cuts per policy epoch; a cache without an epoch
/// layout keeps its legacy single publication.
fn set_policy_epochs(descriptor: &mut Value) -> bool {
    let layout = policy_publication_epochs();
    match descriptor.get_mut("verified_observed_policy_publication_epochs") {
        Some(epochs) if *epochs != layout => {
            *epochs = layout;
            true
        }
        _ => false,
    }
}

fn grid_cells(region: &Region) -> u64 {
    let grid = grid(region);
    grid["grid"]["rows"].as_u64().unwrap_or(0) * grid["grid"]["columns"].as_u64().unwrap_or(0)
}

/// Fetches the region's station metadata once and writes its live setup.
/// This is the only provider contact; it is a single bounded HTTPS request.
pub fn prepare(region: &Region, root: &Path, now_unix_nanos: i64) -> Result<Prepared> {
    prepare_for_rolling(region, root, &root.join("rolling"), now_unix_nanos)
}

fn prepare_for_rolling(
    region: &Region,
    root: &Path,
    rolling_root: &Path,
    now_unix_nanos: i64,
) -> Result<Prepared> {
    let start =
        eew_protocol::ProtocolTimestamp::from_utc(UtcTimestamp::from_unix_nanos(now_unix_nanos)?)
            .to_string();
    let request_target = metadata_target(region, start.get(..19).context("start time")?);
    let request = BoundedHttpsRequest {
        host: region.metadata_host.to_owned(),
        url: format!("https://{}{request_target}", region.metadata_host),
        request_target,
        user_agent: format!("ShakeMon/{}", env!("CARGO_PKG_VERSION")),
        accept: "application/xml".to_owned(),
        accept_encoding: "identity".to_owned(),
        limits: BoundedHttpsLimits {
            maximum_header_bytes: 32 * 1024,
            maximum_header_fields: 64,
            maximum_body_bytes: MAX_STATIONXML_BYTES,
            connect_timeout_ns: 10_000_000_000,
            read_write_timeout_ns: 30_000_000_000,
            request_deadline_ns: 60_000_000_000,
            total_deadline_ns: 90_000_000_000,
        },
    };
    let mut client = BoundedHttpsClient::new().context("TLS client")?;
    let attempt = client.execute(&request);
    let response = match attempt.result {
        Ok(response) => response,
        Err(failure) => bail!("station metadata request failed: {failure}"),
    };
    ensure!(
        response.status == 200,
        "station metadata request returned HTTP {}",
        response.status
    );
    let session = format!("shakemon-live-{now_unix_nanos}");
    write_with_rolling_root(
        region,
        root,
        rolling_root,
        &Metadata::primary(
            region,
            &response.body,
            now_unix_nanos,
            &session,
            &request.url,
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::regional_station::assembly::PhysicalAssembly;

    #[test]
    fn installed_triplets_wait_for_all_three_components_and_search_response_delay() -> Result<()> {
        let sources = [
            "FDSN:CI_USC__H_N_E",
            "FDSN:CI_USC__H_N_N",
            "FDSN:CI_USC__H_N_Z",
        ];
        // An older installed cache: bare source arrays under the shared wait.
        let mut descriptor = json!({"verified_station_assembly": {
            "release": "complete_triplet_or_deadline",
            "maximum_wait_nanos": eew_core::MAX_COMPONENT_REORDER_WINDOW_NANOS,
            "triplets": [sources]}});
        assert!(set_installed_triplets(&mut descriptor));
        assert_eq!(
            descriptor["verified_station_assembly"]["release"],
            TRIPLET_RELEASE
        );
        assert_eq!(
            descriptor["verified_station_assembly"]["triplets"],
            json!([{"sources": sources, "maximum_wait_nanos": TRIPLET_WAIT_NANOS,
                "response_profile": "compensated_delay_search_v7"}])
        );
        assert!(!set_installed_triplets(&mut descriptor));
        let assembly = &descriptor["verified_station_assembly"];
        let resolved = serde_json::from_value::<PhysicalAssembly>(assembly.clone())?.resolve()?;
        assert!(
            resolved
                .values()
                .all(|triplet| triplet.response() == TRIPLET_RESPONSE)
        );

        // A cache from the earlier wait upgrade keeps its wait and gains /7.
        let mut waited = json!({"verified_station_assembly": {
            "release": "complete_triplet_or_deadline",
            "maximum_wait_nanos": eew_core::MAX_COMPONENT_REORDER_WINDOW_NANOS,
            "triplets": [{"sources": sources, "maximum_wait_nanos": TRIPLET_WAIT_NANOS}]}});
        assert!(set_installed_triplets(&mut waited));
        assert_eq!(waited, descriptor);

        // A cache written under the earlier 8 s ceiling moves to the current one.
        let mut eight = json!({"verified_station_assembly": {
            "release": "complete_triplet_or_deadline",
            "maximum_wait_nanos": eew_core::MAX_COMPONENT_REORDER_WINDOW_NANOS,
            "triplets": [{"sources": sources, "maximum_wait_nanos": 8_000_000_000_u64,
                "response_profile": "compensated_delay_search_v7"}]}});
        assert!(set_installed_triplets(&mut eight));
        assert_eq!(eight, descriptor);

        // Another release is not an installed setup and is left alone.
        let mut other = descriptor.clone();
        other["verified_station_assembly"]["release"] = json!("deadline");
        assert!(!set_installed_triplets(&mut other));

        // The shared wait itself stays under its five-second ceiling.
        let mut shared = assembly.clone();
        shared["maximum_wait_nanos"] = json!(TRIPLET_WAIT_NANOS);
        shared["triplets"] = json!([sources]);
        assert!(
            serde_json::from_value::<PhysicalAssembly>(shared)?
                .resolve()
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn installed_policy_epochs_fit_live_cuts_and_upgrade_older_caches() -> Result<()> {
        // The observed-policy writer's epoch budget and per-object headroom.
        const EPOCH_BYTES: u64 = 64 * 1024 * 1024;
        const HEADROOM_BYTES: u64 = 4 * 1024 * 1024;
        const LIVE_CUT_BYTES: u64 = 316_000;
        let per_cut = (EPOCH_BYTES - HEADROOM_BYTES) / u64::from(POLICY_CUTS_PER_EPOCH);
        assert!(per_cut >= 2 * LIVE_CUT_BYTES, "{per_cut} bytes per cut");
        let run_grids = RUN_MILLIS / 500;
        assert!(u64::from(POLICY_EPOCHS) * u64::from(POLICY_CUTS_PER_EPOCH) >= 2 * run_grids);
        let layout: crate::regional_policy_publication::PublicationEpochs =
            serde_json::from_value(policy_publication_epochs())?;
        layout.validate()?;

        let mut older = json!({"verified_observed_policy_publication_epochs":
            {"maximum_epochs": 16, "cuts_per_epoch": 200}});
        assert!(set_policy_epochs(&mut older));
        assert_eq!(
            older["verified_observed_policy_publication_epochs"],
            policy_publication_epochs()
        );
        assert!(!set_policy_epochs(&mut older));
        let mut legacy = json!({"verified_observed_policy": {}});
        assert!(!set_policy_epochs(&mut legacy));
        assert_eq!(legacy, json!({"verified_observed_policy": {}}));
        Ok(())
    }
}
