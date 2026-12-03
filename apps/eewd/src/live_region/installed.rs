use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read},
    path::{Path, PathBuf},
    process::ExitCode,
    time::Duration,
};

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

use super::{Prepared, SOUTHERN_CALIFORNIA, sha256, station_sources};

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

fn live_choice(settings: &Path) -> SetupOutcome {
    match read_preference::<Choice>(&settings.join("live-data.json")) {
        Ok(Some(choice)) if choice.schema_version == 1 && choice.connect => {}
        Ok(Some(choice)) if choice.schema_version == 1 => return SetupOutcome::Disabled,
        Ok(None) => {}
        _ => return SetupOutcome::Unreadable,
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

fn read_cache(root: &Path) -> Result<(PathBuf, PathBuf)> {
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
    ensure!(
        sha256(&read_bounded(&descriptor, 1_048_576)?) == cache.descriptor_sha256
            && sha256(&read_bounded(&rolling, MAX_PREFERENCE_BYTES)?) == cache.rolling_sha256,
        "installed metadata cache pins did not match"
    );
    Ok((descriptor, rolling))
}

fn prepare_cache(root: &Path, now_unix_nanos: i64) -> Result<()> {
    let _owner = lock(root)?;
    if read_cache(root).is_ok() {
        return Ok(());
    }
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
    let result = eew_core::Clock::now(&eew_core::SystemClock::new())
        .map_err(anyhow::Error::from)
        .and_then(|now| prepare_cache(&live_root(settings), now.utc.utc().unix_nanos()));
    match result {
        Ok(()) => SetupOutcome::Ready,
        Err(error) => {
            tracing::warn!(%error, "station metadata preparation is unavailable");
            if error.is::<station_sources::Rejected>() {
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
    let (descriptor, rolling) = read_cache(&root)?;
    ensure!(
        live_choice(settings) == SetupOutcome::Ready,
        "installed live station data preference changed during startup"
    );
    Ok((owner, descriptor, rolling))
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
        fs::write(&descriptor, b"descriptor")?;
        fs::write(&rolling, b"rolling")?;
        fs::write(
            root.join(READY),
            serde_json::to_vec(&Cache {
                schema_version: 1,
                generation: 1,
                descriptor_sha256: sha256(b"descriptor"),
                rolling_sha256: sha256(b"rolling"),
            })?,
        )?;
        let (owner, read_descriptor, read_rolling) = open_installed(settings)?;
        assert_eq!(
            (read_descriptor, read_rolling),
            (descriptor.clone(), rolling)
        );
        assert!(open_installed(settings).is_err());
        drop(owner);
        fs::write(&descriptor, b"tampered")?;
        assert!(open_installed(settings).is_err());
        Ok(())
    }
}
