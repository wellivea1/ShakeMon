use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read},
    path::{Path, PathBuf},
    process::ExitCode,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use eew_core::station_coverage::StationCoverage;
use serde::{Deserialize, Serialize};

use super::{
    LIVE_MAXIMUM_DATA_AGE_NANOS, LIVE_POLICY_MAXIMUM_LEASE_NANOS, Prepared, SOUTHERN_CALIFORNIA,
    sha256, station_sources,
};

const METADATA_MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);
const MAX_PREFERENCE_BYTES: u64 = 8192;
const READY: &str = "installed-setup.json";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Choice {
    schema_version: u32,
    connect: bool,
}

/// Exit codes shared with the pinned Windows launcher. A zero exit means the
/// preparation has a complete, current descriptor, never that stations are live.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SetupOutcome {
    Ready = 0,
    ChooseRegion = 10,
    Disabled = 11,
    Unsupported = 12,
    Unreadable = 13,
    MetadataUnreachable = 15,
    MetadataRejected = 16,
    LocalFailure = 17,
    Busy = 18,
    NoStations = 19,
    InventoryOnly = 20,
    NoSelectedMetadata = 21,
}

impl From<SetupOutcome> for ExitCode {
    fn from(outcome: SetupOutcome) -> Self {
        Self::from(outcome as u8)
    }
}

fn read_bounded(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)?.take(limit + 1).read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "file is too large",
        ));
    }
    Ok(bytes)
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> io::Result<T> {
    let bytes = read_bounded(path, MAX_PREFERENCE_BYTES)?;
    serde_json::from_slice(&bytes)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

fn read_preference<T: serde::de::DeserializeOwned>(path: &Path) -> io::Result<Option<T>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => read_json(path).map(Some),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "expected a preference file",
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn coverage(settings: &Path) -> io::Result<Option<StationCoverage>> {
    StationCoverage::load(&settings.join("station-coverage.json"))
}

fn live_choice(settings: &Path) -> SetupOutcome {
    match read_preference::<Choice>(&settings.join("live-data.json")) {
        Ok(Some(choice)) if choice.schema_version == 1 && choice.connect => {}
        Ok(Some(choice)) if choice.schema_version == 1 => return SetupOutcome::Disabled,
        Ok(None) => {}
        _ => return SetupOutcome::Unreadable,
    }
    match coverage(settings) {
        Ok(Some(plan)) if plan.stations.is_empty() => return SetupOutcome::NoStations,
        Ok(Some(plan)) if plan.installed_stations().next().is_none() => {
            return SetupOutcome::InventoryOnly;
        }
        Ok(Some(_)) => return SetupOutcome::Ready,
        Ok(None) => {}
        Err(_) => return SetupOutcome::Unreadable,
    }
    match read_preference::<String>(&settings.join("startup-region.json")) {
        Ok(Some(region)) if region == SOUTHERN_CALIFORNIA.id => SetupOutcome::Ready,
        Ok(Some(_)) => SetupOutcome::Unsupported,
        Ok(None) => SetupOutcome::ChooseRegion,
        Err(_) => SetupOutcome::Unreadable,
    }
}

fn live_root(settings: &Path) -> PathBuf {
    settings.join("live").join(SOUTHERN_CALIFORNIA.id)
}

#[derive(Debug, thiserror::Error)]
#[error("another ShakeMon process owns the installed live setup")]
struct Busy;

fn lock(root: &Path) -> Result<File> {
    fs::create_dir_all(root)?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join("installed-owner.lock"))?;
    match file.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Err(Busy.into()),
        Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
    }
    Ok(file)
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Cache {
    schema_version: u32,
    generation: i64,
    descriptor_sha256: String,
    rolling_sha256: String,
}

fn generation_root(root: &Path, generation: i64) -> PathBuf {
    root.join(format!("metadata-{generation}"))
}

struct CachedSetup {
    descriptor: PathBuf,
    original_bytes: Vec<u8>,
    rolling: PathBuf,
}

fn read_cache(root: &Path) -> Result<CachedSetup> {
    let ready = root.join(READY);
    let age = fs::metadata(&ready)?.modified()?.elapsed()?;
    ensure!(
        age < METADATA_MAX_AGE,
        "installed station metadata has expired"
    );
    let cache = read_json::<Cache>(&ready)?;
    ensure!(
        cache.schema_version == 1,
        "unknown installed metadata cache version"
    );
    let generation = generation_root(root, cache.generation);
    let descriptor = generation.join("base").join("regional.json");
    let rolling = generation.join("rolling.json");
    let original_bytes = read_bounded(&descriptor, 1_048_576)?;
    ensure!(
        sha256(&original_bytes) == cache.descriptor_sha256
            && sha256(&read_bounded(&rolling, MAX_PREFERENCE_BYTES)?) == cache.rolling_sha256,
        "installed metadata cache pins did not match"
    );
    Ok(CachedSetup {
        descriptor,
        original_bytes,
        rolling,
    })
}

#[derive(Debug, thiserror::Error)]
#[error("the selected station sources have no admitted three-component response in this inventory")]
struct NoSelectedMetadata;

fn select_stations(descriptor: &mut serde_json::Value, choice: &StationCoverage) -> Result<bool> {
    use std::collections::BTreeSet;
    let requested: BTreeSet<_> = choice.installed_stations().collect();
    let slots = descriptor["stations"]
        .as_array_mut()
        .context("installed station list")?;
    let original = slots.len();
    slots.retain(|s| {
        s["network"] == "CI"
            && s["station"]
                .as_str()
                .is_some_and(|code| requested.contains(code))
    });
    if slots.is_empty() {
        return Err(NoSelectedMetadata.into());
    }
    if slots.len() == original {
        return Ok(false);
    }
    let selected: BTreeSet<String> = slots
        .iter()
        .filter_map(|s| s["station"].as_str().map(str::to_owned))
        .collect();
    let profiles = descriptor["connections"][0]["profiles"]
        .as_array_mut()
        .context("installed station profiles")?;
    // Generated installed profile filenames carry the exact station code.
    profiles.retain(|p| {
        p["path"]
            .as_str()
            .and_then(|path| {
                Path::new(path)
                    .file_stem()?
                    .to_str()?
                    .strip_prefix("profile-")
            })
            .is_some_and(|code| selected.contains(code))
    });
    ensure!(
        profiles.len() == selected.len(),
        "selected station profile pins do not match"
    );
    let groups = descriptor["verified_station_assembly"]["triplets"]
        .as_array_mut()
        .context("installed component groups")?;
    groups.retain(|g| {
        // Older caches list bare source arrays; current ones use objects.
        g.get("sources")
            .unwrap_or(g)
            .get(0)
            .and_then(serde_json::Value::as_str)
            .and_then(|name| name.strip_prefix("FDSN:CI_")?.split_once('_'))
            .is_some_and(|(code, _)| selected.contains(code))
    });
    ensure!(
        groups.len() == selected.len(),
        "selected station profile pins do not match"
    );
    Ok(true)
}

/// Atomically writes a content-addressed JSON file under `directory`, verifying
/// existing bytes when the identical digest was already materialized.
fn write_content_addressed(
    directory: &Path,
    name: &str,
    bytes: &[u8],
    digest: &str,
) -> Result<PathBuf> {
    let target = directory.join(name);
    if target.try_exists()? {
        ensure!(
            sha256(&read_bounded(&target, 1_048_576)?) == digest,
            "upgraded pin did not match"
        );
    } else {
        use std::io::Write;
        let mut temp = tempfile::NamedTempFile::new_in(directory)?;
        temp.write_all(bytes)?;
        temp.as_file().sync_all()?;
        temp.persist_noclobber(&target)?;
    }
    Ok(target)
}

/// Upgrades older cached 10 s grid/policy timing pins to the 25 s live ceilings
/// using additive content-addressed sibling files, leaving originals untouched.
fn upgrade_live_timing_pins(descriptor: &mut serde_json::Value, base_dir: &Path) -> Result<bool> {
    let mut changed = false;
    if let Some(grid_pin) = descriptor.get_mut("verified_direct_motion")
        && let (Some(path_str), Some(expected_sha)) =
            (grid_pin["path"].as_str(), grid_pin["sha256"].as_str())
    {
        let pin_path = Path::new(path_str);
        if pin_path.is_file() {
            let raw = read_bounded(pin_path, 1_048_576)?;
            if sha256(&raw) == expected_sha {
                let mut config: serde_json::Value = serde_json::from_slice(&raw)?;
                if config["maximum_data_age_nanos"]
                    .as_i64()
                    .is_some_and(|age| age < LIVE_MAXIMUM_DATA_AGE_NANOS)
                {
                    config["maximum_data_age_nanos"] =
                        serde_json::json!(LIVE_MAXIMUM_DATA_AGE_NANOS);
                    let upgraded = serde_json::to_vec_pretty(&config)?;
                    let digest = sha256(&upgraded);
                    let target = write_content_addressed(
                        base_dir,
                        &format!("grid-{digest}.json"),
                        &upgraded,
                        &digest,
                    )?;
                    grid_pin["path"] = serde_json::json!(target);
                    grid_pin["sha256"] = serde_json::json!(digest);
                    changed = true;
                }
            }
        }
    }
    if let Some(policy_pin) = descriptor.get_mut("verified_observed_policy")
        && let (Some(path_str), Some(expected_sha)) =
            (policy_pin["path"].as_str(), policy_pin["sha256"].as_str())
    {
        let pin_path = Path::new(path_str);
        if pin_path.is_file() {
            let raw = read_bounded(pin_path, 1_048_576)?;
            if sha256(&raw) == expected_sha {
                let mut config: serde_json::Value = serde_json::from_slice(&raw)?;
                if let Some(profiles) = config["policy"]["profiles"].as_array_mut() {
                    let mut policy_changed = false;
                    for profile in profiles {
                        if profile["maximum_lease_nanos"]
                            .as_u64()
                            .is_some_and(|lease| lease < LIVE_POLICY_MAXIMUM_LEASE_NANOS)
                        {
                            profile["maximum_lease_nanos"] =
                                serde_json::json!(LIVE_POLICY_MAXIMUM_LEASE_NANOS);
                            policy_changed = true;
                        }
                    }
                    if policy_changed {
                        let upgraded = serde_json::to_vec_pretty(&config)?;
                        let digest = sha256(&upgraded);
                        let target = write_content_addressed(
                            base_dir,
                            &format!("policy-{digest}.json"),
                            &upgraded,
                            &digest,
                        )?;
                        policy_pin["path"] = serde_json::json!(target);
                        policy_pin["sha256"] = serde_json::json!(digest);
                        changed = true;
                    }
                }
            }
        }
    }
    Ok(changed)
}

/// Older installed caches can reuse their verified instrument metadata even
/// during a provider outage. Publish an additive, content-addressed run
/// descriptor so all earlier run and descriptor pins keep their meaning.
fn installed_descriptor(
    original: PathBuf,
    bytes: &[u8],
    choice: Option<&StationCoverage>,
) -> Result<PathBuf> {
    let mut descriptor: serde_json::Value = serde_json::from_slice(bytes)?;
    ensure!(
        descriptor.is_object(),
        "invalid installed regional descriptor"
    );
    let base_dir = original
        .parent()
        .context("installed descriptor directory")?;
    let intake_changed = super::set_installed_intake(&mut descriptor);
    let timing_changed = upgrade_live_timing_pins(&mut descriptor, base_dir)?;
    let selection_changed = if let Some(choice) = choice {
        select_stations(&mut descriptor, choice)?
    } else {
        false
    };
    if !intake_changed && !timing_changed && !selection_changed {
        return Ok(original);
    }
    let bytes = serde_json::to_vec_pretty(&descriptor)?;
    let digest = sha256(&bytes);
    write_content_addressed(
        base_dir,
        &format!("regional-{digest}.json"),
        &bytes,
        &digest,
    )
}

fn prepare_cache(root: &Path, choice: Option<&StationCoverage>) -> Result<()> {
    let _owner = lock(root)?;
    if let Ok(cached) = read_cache(root) {
        installed_descriptor(cached.descriptor, &cached.original_bytes, choice)?;
        return Ok(());
    }
    let ntp = eew_core::NtpClock::new();
    let snap = ntp.sync_blocking(
        eew_core::DEFAULT_NTP_SERVERS,
        eew_core::DEFAULT_QUERY_TIMEOUT,
    );
    if snap.synced {
        tracing::info!(
            server = snap.server.as_deref().unwrap_or(""),
            offset_ms = snap.offset_nanos.unwrap_or(0) / 1_000_000,
            "NTP clock synchronized before station metadata fetch"
        );
    }
    let now_unix_nanos = eew_core::Clock::now(&ntp)?.utc.utc().unix_nanos();
    // Fresh preparations have their own paths. Prior run descriptors still
    // refer to their original StationXML and grid bytes.
    let destination = generation_root(root, now_unix_nanos);
    fs::create_dir(&destination)?;
    let Prepared {
        descriptor,
        rolling,
        ..
    } = station_sources::prepare(
        &SOUTHERN_CALIFORNIA,
        &destination,
        &root.join("rolling"),
        now_unix_nanos,
    )
    .inspect_err(|_| {
        // A network outage can last days. Reclaim an empty failed generation
        // while retaining any materialized artifacts after a local write fault.
        let _empty_generation = fs::remove_dir(&destination);
    })?;
    let cache = Cache {
        schema_version: 1,
        generation: now_unix_nanos,
        descriptor_sha256: sha256(&read_bounded(&descriptor, 1_048_576)?),
        rolling_sha256: sha256(&read_bounded(&rolling, MAX_PREFERENCE_BYTES)?),
    };
    let temporary = tempfile::NamedTempFile::new_in(root)?;
    serde_json::to_writer(temporary.as_file(), &cache)?;
    temporary.as_file().sync_all()?;
    temporary.persist(root.join(READY))?;
    if choice.is_some() {
        let cached = read_cache(root)?;
        installed_descriptor(cached.descriptor, &cached.original_bytes, choice)?;
    }
    Ok(())
}

/// Reads the installed preferences before acquiring any station metadata.
/// Only the supported region plus an enabled or genuinely absent choice may
/// contact the provider.
pub fn prepare_installed(settings: &Path) -> SetupOutcome {
    let choice = live_choice(settings);
    if choice != SetupOutcome::Ready {
        return choice;
    }
    let result = coverage(settings)
        .map_err(anyhow::Error::from)
        .and_then(|selection| prepare_cache(&live_root(settings), selection.as_ref()));
    match result {
        Ok(()) => SetupOutcome::Ready,
        Err(error) => {
            tracing::warn!(%error, "station metadata preparation is unavailable");
            if error.is::<NoSelectedMetadata>() {
                SetupOutcome::NoSelectedMetadata
            } else if error.is::<station_sources::Rejected>() {
                SetupOutcome::MetadataRejected
            } else if error.is::<station_sources::Unreachable>() {
                SetupOutcome::MetadataUnreachable
            } else if error.is::<Busy>() {
                SetupOutcome::Busy
            } else {
                SetupOutcome::LocalFailure
            }
        }
    }
}

/// Holds the installed live owner lock for the lifetime of this daemon.
/// Recheck the choice because it can change while metadata is being fetched.
pub fn open_installed(settings: &Path) -> Result<(File, PathBuf, PathBuf)> {
    ensure!(
        live_choice(settings) == SetupOutcome::Ready,
        "installed live station data is not enabled for the supported region"
    );
    let root = live_root(settings);
    let owner = lock(&root)?;
    let selection = coverage(settings)?;
    let cached = read_cache(&root)?;
    let descriptor = installed_descriptor(
        cached.descriptor,
        &cached.original_bytes,
        selection.as_ref(),
    )?;
    ensure!(
        live_choice(settings) == SetupOutcome::Ready && coverage(settings)? == selection,
        "installed live station data preference changed during startup"
    );
    Ok((owner, descriptor, cached.rolling))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_supported_region_with_a_valid_enabled_or_absent_choice_can_connect() -> Result<()> {
        let home = tempfile::tempdir()?;
        let settings = home.path();
        assert_eq!(live_choice(settings), SetupOutcome::ChooseRegion);

        fs::write(
            settings.join("startup-region.json"),
            r#""metropolitan-france""#,
        )?;
        assert_eq!(live_choice(settings), SetupOutcome::Unsupported);
        fs::write(
            settings.join("startup-region.json"),
            r#""southern-california""#,
        )?;
        assert_eq!(live_choice(settings), SetupOutcome::Ready);

        let preference = settings.join("live-data.json");
        fs::write(
            &preference,
            b" \n { \"connect\": true, \"schema_version\": 1 } \n",
        )?;
        assert_eq!(live_choice(settings), SetupOutcome::Ready);
        fs::write(&preference, br#"{"schema_version":1,"connect":false}"#)?;
        assert_eq!(live_choice(settings), SetupOutcome::Disabled);
        assert!(open_installed(settings).is_err());
        assert!(!live_root(settings).exists());

        for value in [
            "",
            r#"{"schema_version":2,"connect":true}"#,
            r#"{"schema_version":1,"connect":false,"connect":true}"#,
            r#"{"schema_version":1,"connect":true,"extra":1}"#,
            r#"{"schema_version":1,"connect":"true"}"#,
            r#"{"schema_version":1,"extra":{"connect":true}}"#,
        ] {
            fs::write(&preference, value)?;
            assert_eq!(live_choice(settings), SetupOutcome::Unreadable, "{value:?}");
        }
        fs::write(&preference, [" "; 8193].concat())?;
        assert_eq!(live_choice(settings), SetupOutcome::Unreadable);
        fs::remove_file(&preference)?;
        fs::create_dir(&preference)?;
        assert_eq!(live_choice(settings), SetupOutcome::Unreadable);
        Ok(())
    }

    #[test]
    fn custom_coverage_filters_every_subscribed_profile_and_preserves_original_metadata()
    -> Result<()> {
        use eew_core::station_coverage::{CoverageProvider, StationCoverage, StationSubscription};
        use serde_json::json;
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("regional.json");
        let old = json!({"stations":[{"network":"CI","station":"USC"},{"network":"CI","station":"RPV"}],
            "connections":[{"id":"earthscope","profiles":[{"path":"base/profile-RPV.toml","sha256":"r"},{"path":"base/profile-USC.toml","sha256":"u"}]}],
            "verified_station_assembly":{"triplets":[["FDSN:CI_RPV__H_N_E","FDSN:CI_RPV__H_N_N","FDSN:CI_RPV__H_N_Z"],["FDSN:CI_USC__H_N_E","FDSN:CI_USC__H_N_N","FDSN:CI_USC__H_N_Z"]]},
            "metadata":[{"sha256":"original"}]});
        let bytes = serde_json::to_vec(&old)?;
        fs::write(&path, &bytes)?;
        let plan_path = dir.path().join("station-coverage.json");
        let mut plan = StationCoverage::empty();
        fs::write(&plan_path, serde_json::to_vec(&plan)?)?;
        assert_eq!(live_choice(dir.path()), SetupOutcome::NoStations);
        plan.stations.insert(StationSubscription {
            provider: CoverageProvider::Resif,
            network: "FR".into(),
            station: "TEST".into(),
        });
        fs::write(&plan_path, serde_json::to_vec(&plan)?)?;
        assert_eq!(live_choice(dir.path()), SetupOutcome::InventoryOnly);
        plan.stations.insert(StationSubscription {
            provider: CoverageProvider::Earthscope,
            network: "CI".into(),
            station: "USC".into(),
        });
        fs::write(&plan_path, serde_json::to_vec(&plan)?)?;
        assert_eq!(live_choice(dir.path()), SetupOutcome::Ready);
        let derived = installed_descriptor(path.clone(), &bytes, Some(&plan))?;
        let output: serde_json::Value = serde_json::from_slice(&fs::read(derived)?)?;
        assert_eq!(
            output["stations"],
            json!([{"network":"CI","station":"USC"}])
        );
        assert_eq!(
            output["connections"][0]["profiles"],
            json!([{"path":"base/profile-USC.toml","sha256":"u"}])
        );
        assert_eq!(
            output["verified_station_assembly"]["triplets"],
            json!([old["verified_station_assembly"]["triplets"][1]])
        );
        assert_eq!(output["metadata"], old["metadata"]);
        assert_eq!(fs::read(path)?, bytes);
        Ok(())
    }

    #[test]
    fn installed_preparation_is_pinned_and_live_ownership_is_exclusive() -> Result<()> {
        let home = tempfile::tempdir()?;
        let settings = home.path();
        fs::write(
            settings.join("startup-region.json"),
            r#""southern-california""#,
        )?;
        let root = live_root(settings);
        let generation = generation_root(&root, 1);
        fs::create_dir_all(generation.join("base"))?;
        let descriptor = generation.join("base").join("regional.json");
        let rolling = generation.join("rolling.json");
        let previous = br#"{"schema_version":"eew.development-regional/1","metadata":[{"sha256":"test pin"}]}"#;
        fs::write(&descriptor, previous)?;
        fs::write(&rolling, b"rolling")?;
        fs::write(
            root.join(READY),
            serde_json::to_vec(&Cache {
                schema_version: 1,
                generation: 1,
                descriptor_sha256: sha256(previous),
                rolling_sha256: sha256(b"rolling"),
            })?,
        )?;
        let (owner, read_descriptor, read_rolling) = open_installed(settings)?;
        assert_ne!(read_descriptor, descriptor);
        assert_eq!(read_rolling, rolling);
        assert_eq!(fs::read(&descriptor)?, previous);
        let effective: serde_json::Value = serde_json::from_slice(&fs::read(&read_descriptor)?)?;
        assert_eq!(effective["verified_buffered_capture"], true);
        assert_eq!(
            effective["verified_raw_capture_epochs"]["records_per_epoch"],
            64
        );
        assert_eq!(effective["metadata"][0]["sha256"], "test pin");
        assert_eq!(
            installed_descriptor(descriptor.clone(), previous, None)?,
            read_descriptor
        );
        assert!(open_installed(settings).is_err());
        drop(owner);
        fs::write(&descriptor, b"tampered")?;
        assert!(open_installed(settings).is_err());
        Ok(())
    }

    #[test]
    fn installed_descriptor_upgrades_legacy_10s_grid_and_policy_pins_additively() -> Result<()> {
        use serde_json::json;
        let dir = tempfile::tempdir()?;
        let base = dir.path();
        let grid_path = base.join("grid.json");
        let grid_bytes = serde_json::to_vec_pretty(&json!({
            "grid": {"grid_id": "test.0p2deg", "crs": "EPSG:4326", "rows": 2, "columns": 2,
                "min_latitude_deg": 33.0, "max_latitude_deg": 34.0,
                "min_longitude_deg": -119.0, "max_longitude_deg": -118.0},
            "radius_km": 40.0, "decay_exponent": 1.0, "extrapolation_radius_km": 15.0,
            "maximum_data_age_nanos": 10_000_000_000_i64
        }))?;
        fs::write(&grid_path, &grid_bytes)?;
        let policy_path = base.join("policy.json");
        let policy_bytes = serde_json::to_vec_pretty(&json!({
            "policy": {"profiles": [{"policy_id": "shakemon.experimental.pga-mmi5",
                "maximum_lease_nanos": 10_000_000_000_u64}]}
        }))?;
        fs::write(&policy_path, &policy_bytes)?;
        let descriptor_path = base.join("regional.json");
        let descriptor_bytes = serde_json::to_vec_pretty(&json!({
            "schema_version": "eew.development-regional/1",
            "verified_buffered_capture": true,
            "verified_raw_capture_epochs": {"records_per_epoch": 64, "maximum_epochs": 64},
            "verified_direct_motion": {"path": grid_path, "sha256": sha256(&grid_bytes), "authority": "test"},
            "verified_observed_policy": {"path": policy_path, "sha256": sha256(&policy_bytes), "authority": "test"}
        }))?;
        fs::write(&descriptor_path, &descriptor_bytes)?;

        let upgraded_path = installed_descriptor(descriptor_path.clone(), &descriptor_bytes, None)?;
        assert_ne!(upgraded_path, descriptor_path);
        // Originals remain untouched.
        assert_eq!(fs::read(&grid_path)?, grid_bytes);
        assert_eq!(fs::read(&policy_path)?, policy_bytes);
        assert_eq!(fs::read(&descriptor_path)?, descriptor_bytes);

        let upgraded: serde_json::Value = serde_json::from_slice(&fs::read(&upgraded_path)?)?;
        let new_grid_path =
            PathBuf::from(upgraded["verified_direct_motion"]["path"].as_str().unwrap());
        let new_grid_bytes = fs::read(&new_grid_path)?;
        assert_eq!(
            sha256(&new_grid_bytes),
            upgraded["verified_direct_motion"]["sha256"]
        );
        let new_grid: serde_json::Value = serde_json::from_slice(&new_grid_bytes)?;
        assert_eq!(
            new_grid["maximum_data_age_nanos"],
            LIVE_MAXIMUM_DATA_AGE_NANOS
        );

        let new_policy_path = PathBuf::from(
            upgraded["verified_observed_policy"]["path"]
                .as_str()
                .unwrap(),
        );
        let new_policy_bytes = fs::read(&new_policy_path)?;
        assert_eq!(
            sha256(&new_policy_bytes),
            upgraded["verified_observed_policy"]["sha256"]
        );
        let new_policy: serde_json::Value = serde_json::from_slice(&new_policy_bytes)?;
        assert_eq!(
            new_policy["policy"]["profiles"][0]["maximum_lease_nanos"],
            LIVE_POLICY_MAXIMUM_LEASE_NANOS
        );
        // Re-running is idempotent and returns the same content-addressed path.
        assert_eq!(
            installed_descriptor(descriptor_path, &descriptor_bytes, None)?,
            upgraded_path
        );
        Ok(())
    }
}
