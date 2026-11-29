use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
};

use eew_domain::ContentHash;
use eew_protocol::Sha256Hex;
use serde::Deserialize;
use sha2::{Digest, Sha256};

const MAX_CATALOG_BYTES: u64 = 64 * 1024;
const BUNDLED_IDS: [&str; 2] = ["southern-california", "metropolitan-france"];
const CHANNELS: [&str; 3] = ["HHE", "HHN", "HHZ"];

#[derive(Clone, Debug)]
pub(crate) struct RegionCatalog {
    pub(crate) regions: [Region; 2],
}

#[derive(Clone, Debug)]
pub(crate) struct Region {
    pub(crate) id: String,
    pub(crate) label: String,
    pub(crate) session_id: String,
    pub(crate) descriptor_path: PathBuf,
    pub(crate) descriptor_sha256: Sha256Hex,
    /// West, south, east and north in longitude and latitude degrees.
    pub(crate) extent: [f64; 4],
    pub(crate) stations: Vec<RegionStation>,
    pub(crate) duration_s: u32,
    pub(crate) sample_rate_hz: u32,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RegionStation {
    pub(crate) id: String,
    pub(crate) lat: f64,
    pub(crate) lon: f64,
    pub(crate) channels: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CatalogEntry {
    id: String,
    label: String,
    session_id: String,
    session_path: String,
    session_sha256: Sha256Hex,
    extent: [f64; 4],
    stations: Vec<RegionStation>,
    duration_s: u32,
    sample_rate_hz: u32,
}

impl RegionCatalog {
    /// Load the pinned catalog from the installed payload directory.
    pub(crate) fn load(path: &Path, expected_sha256: &Sha256Hex) -> Result<Self, String> {
        if !path.is_absolute() {
            return Err("The installed region catalog requires an absolute path.".to_owned());
        }
        let directory = path
            .parent()
            .ok_or("Missing installed payload directory.")?;
        let directory = fs::canonicalize(directory)
            .map_err(|_| "Cannot open the installed payload directory.")?;
        let path =
            fs::canonicalize(path).map_err(|_| "Cannot locate the installed region catalog.")?;
        if path.parent() != Some(directory.as_path()) {
            return Err("The region catalog resolves outside the installed payload.".to_owned());
        }
        let bytes = read_catalog(&path)?;
        if ContentHash::from_bytes(Sha256::digest(&bytes).into()) != expected_sha256.content_hash()
        {
            return Err("The installed region catalog SHA-256 does not match.".to_owned());
        }
        let [first, second]: [CatalogEntry; 2] = serde_json::from_slice(&bytes)
            .map_err(|error| format!("Invalid installed region catalog ({error})."))?;
        if first.id == second.id {
            return Err("The installed region catalog repeats a region ID.".to_owned());
        }
        let regions = [first.resolve(&directory)?, second.resolve(&directory)?];
        let mut station_ids = BTreeSet::new();
        for station in regions.iter().flat_map(|region| &region.stations) {
            if !station_ids.insert(&station.id) {
                return Err("The installed region catalog repeats a station ID.".to_owned());
            }
        }
        Ok(Self { regions })
    }
}

fn read_catalog(path: &Path) -> Result<Vec<u8>, String> {
    let metadata = path
        .metadata()
        .map_err(|_| "Cannot read the installed region catalog.")?;
    if !metadata.is_file() || metadata.len() > MAX_CATALOG_BYTES {
        return Err("The installed region catalog must be a bounded regular file.".to_owned());
    }
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|file| file.take(MAX_CATALOG_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|_| "Cannot read the installed region catalog.")?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_CATALOG_BYTES {
        return Err("The installed region catalog exceeds its byte limit.".to_owned());
    }
    Ok(bytes)
}

impl CatalogEntry {
    fn resolve(self, directory: &Path) -> Result<Region, String> {
        if !BUNDLED_IDS.contains(&self.id.as_str())
            || self.session_id != format!("shakemon.authored.{}", self.id)
        {
            return Err(
                "The installed region catalog has an unknown region or session ID.".to_owned(),
            );
        }
        if self.label.trim() != self.label
            || self.label.is_empty()
            || self.label.chars().count() > 96
            || self.label.chars().any(char::is_control)
            || self.duration_s == 0
            || self.sample_rate_hz == 0
        {
            return Err(format!(
                "Invalid replay label, duration or sample rate for {}.",
                self.id
            ));
        }
        let [west, south, east, north] = self.extent;
        if !((-180.0..east).contains(&west)
            && east <= 180.0
            && (-90.0..north).contains(&south)
            && north <= 90.0)
        {
            return Err(format!("Invalid region extent for {}.", self.id));
        }
        if self.stations.len() != 3
            || self.stations.iter().any(|station| {
                !station.valid()
                    || !(south..=north).contains(&station.lat)
                    || !(west..=east).contains(&station.lon)
            })
        {
            return Err(format!("Invalid offline station roster for {}.", self.id));
        }
        let descriptor_path = resolve_descriptor(directory, &self.id, &self.session_path)?;
        Ok(Region {
            id: self.id,
            label: self.label,
            session_id: self.session_id,
            descriptor_path,
            descriptor_sha256: self.session_sha256,
            extent: self.extent,
            stations: self.stations,
            duration_s: self.duration_s,
            sample_rate_hz: self.sample_rate_hz,
        })
    }
}

impl RegionStation {
    fn valid(&self) -> bool {
        self.id
            .strip_prefix("XF.")
            .and_then(|id| id.strip_suffix(".00"))
            .is_some_and(|code| {
                (1..=5).contains(&code.len())
                    && code
                        .bytes()
                        .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
            })
            && self.channels.len() == CHANNELS.len()
            && CHANNELS
                .iter()
                .all(|&code| self.channels.iter().any(|channel| channel == code))
    }
}

fn resolve_descriptor(directory: &Path, id: &str, reference: &str) -> Result<PathBuf, String> {
    let components = reference.split(|ch| ch == '/' || (cfg!(windows) && ch == '\\'));
    if !components.eq(["sessions", id, "session.json"]) {
        return Err(format!(
            "Invalid installed replay descriptor path for {id}."
        ));
    }
    let path = directory
        .join("sessions")
        .join(id)
        .join("session.json")
        .canonicalize()
        .map_err(|_| format!("Cannot locate the installed replay descriptor for {id}."))?;
    if !path.starts_with(directory) {
        return Err(format!(
            "The replay descriptor for {id} resolves outside the installed payload."
        ));
    }
    if !path.is_file() {
        return Err(format!(
            "The installed replay descriptor for {id} is not a regular file."
        ));
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use tempfile::TempDir;

    fn fixture() -> Result<(TempDir, PathBuf, Value), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let payload = temp.path().join("installed payload");
        let entries = [
            (
                "Southern California",
                "SCA",
                [-121.2, 31.55, -115.1, 36.4],
                34.0,
                -118.0,
            ),
            (
                "Metropolitan France",
                "FRA",
                [-5.8, 41.0, 9.9, 51.5],
                47.0,
                4.0,
            ),
        ];
        let mut catalog = Vec::new();
        for (id, (label, code, extent, lat, lon)) in BUNDLED_IDS.into_iter().zip(entries) {
            let relative = format!("sessions/{id}/session.json");
            fs::create_dir_all(payload.join("sessions").join(id))?;
            // These bytes are opaque to the console. The daemon checks the pin.
            fs::write(payload.join(&relative), b"descriptor fixture")?;
            catalog.push(json!({
                "id":id,
                "label":label,
                "session_id":format!("shakemon.authored.{id}"),
                "session_path":relative,
                "session_sha256":"a".repeat(64),
                "extent":extent,
                "stations": (1..=3).map(|index| json!({
                    "id":format!("XF.{code}{index}.00"), "lat":lat, "lon":lon,
                    "channels":["HHZ","HHN","HHE"],
                })).collect::<Vec<_>>(),
                "duration_s":12,
                "sample_rate_hz":100,
            }));
        }
        Ok((temp, payload.join("regions.json"), json!(catalog)))
    }

    fn write_catalog(path: &Path, bytes: &[u8]) -> Result<Sha256Hex, std::io::Error> {
        fs::write(path, bytes)?;
        Ok(Sha256Hex::from_content_hash(ContentHash::from_bytes(
            Sha256::digest(bytes).into(),
        )))
    }

    #[test]
    fn installed_catalog_resolves_both_replays_without_opening_descriptors()
    -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, path, input) = fixture()?;
        let digest = write_catalog(&path, &serde_json::to_vec(&input)?)?;
        let catalog = RegionCatalog::load(&path, &digest)?;
        let root = path.parent().ok_or("missing fixture payload")?;
        for region in &catalog.regions {
            let expected = root.join("sessions").join(&region.id).join("session.json");
            assert_eq!(region.descriptor_path, expected.canonicalize()?);
            assert!(region.descriptor_path.is_absolute());
            assert_eq!(region.descriptor_sha256.to_hex(), "a".repeat(64));
            assert_eq!(
                region.session_id,
                format!("shakemon.authored.{}", region.id)
            );
            assert_eq!(region.stations.len(), 3);
            assert_eq!(region.duration_s, 12);
            assert_eq!(region.sample_rate_hz, 100);
        }
        assert_eq!(catalog.regions[0].label, "Southern California");
        assert_eq!(catalog.regions[1].label, "Metropolitan France");
        assert_eq!(catalog.regions[0].extent, [-121.2, 31.55, -115.1, 36.4]);
        Ok(())
    }

    #[test]
    fn catalog_refuses_unpinned_and_oversized_bytes() -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, path, input) = fixture()?;
        let bytes = serde_json::to_vec(&input)?;
        let digest = write_catalog(&path, &bytes)?;
        fs::write(&path, [bytes.as_slice(), b"\n"].concat())?;
        assert!(RegionCatalog::load(&path, &digest).is_err_and(|error| error.contains("SHA-256")));
        let too_large = vec![b' '; usize::try_from(MAX_CATALOG_BYTES)? + 1];
        let digest = write_catalog(&path, &too_large)?;
        assert!(RegionCatalog::load(&path, &digest).is_err_and(|error| error.contains("bounded")));
        Ok(())
    }

    #[test]
    fn catalog_refuses_invalid_fields_and_duplicate_rosters()
    -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, path, original) = fixture()?;
        let mut repeated_region = original.clone();
        repeated_region[1] = original[0].clone();
        let mut unstable_session = original.clone();
        unstable_session[0]["session_id"] = json!("another.session");
        let mut bad_extent = original.clone();
        bad_extent[0]["extent"] = json!([-115.1, 31.55, -121.2, 36.4]);
        let mut outside = original.clone();
        outside[0]["stations"][1]["lat"] = json!(0.0);
        let mut repeated_station = original.clone();
        repeated_station[0]["stations"][1]["id"] = original[0]["stations"][0]["id"].clone();
        let mut repeated_channel = original.clone();
        repeated_channel[0]["stations"][1]["channels"] = json!(["HHZ", "HHN", "HHN"]);
        let mut unknown_field = original.clone();
        unknown_field[0]["live"] = json!(true);
        let mut unknown_station_field = original.clone();
        unknown_station_field[0]["stations"][0]["live"] = json!(true);
        for invalid in [
            repeated_region,
            unstable_session,
            bad_extent,
            outside,
            repeated_station,
            repeated_channel,
            unknown_field,
            unknown_station_field,
        ] {
            let digest = write_catalog(&path, &serde_json::to_vec(&invalid)?)?;
            assert!(RegionCatalog::load(&path, &digest).is_err());
        }
        let duplicate = serde_json::to_string(&original)?
            .replace("\"duration_s\":12", "\"duration_s\":12,\"duration_s\":12");
        let digest = write_catalog(&path, duplicate.as_bytes())?;
        assert!(RegionCatalog::load(&path, &digest).is_err());
        Ok(())
    }

    #[test]
    fn catalog_refuses_path_traversal_and_absolute_descriptor_references()
    -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, path, mut input) = fixture()?;
        let payload = path.parent().ok_or("missing fixture payload")?;
        let absolute = payload.join("sessions/southern-california/session.json");
        let absolute = absolute.to_str().ok_or("fixture path is not UTF-8")?;
        for invalid in [
            "sessions/./southern-california/session.json",
            "sessions/../southern-california/session.json",
            "sessions//southern-california/session.json",
            "sessions/metropolitan-france/session.json",
            "C:sessions/southern-california/session.json",
            absolute,
        ] {
            input[0]["session_path"] = json!(invalid);
            let digest = write_catalog(&path, &serde_json::to_vec(&input)?)?;
            assert!(
                RegionCatalog::load(&path, &digest)
                    .is_err_and(|error| error.contains("descriptor path"))
            );
        }
        let digest = write_catalog(&path, &serde_json::to_vec(&input)?)?;
        assert!(
            RegionCatalog::load(Path::new("regions.json"), &digest)
                .is_err_and(|error| error.contains("absolute"))
        );
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn native_windows_descriptor_separators_resolve_the_same_file()
    -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, path, mut input) = fixture()?;
        input[0]["session_path"] = json!(r"sessions\southern-california\session.json");
        let digest = write_catalog(&path, &serde_json::to_vec(&input)?)?;
        let catalog = RegionCatalog::load(&path, &digest)?;
        let root = path.parent().ok_or("missing fixture payload")?;
        let descriptor = root
            .join("sessions/southern-california/session.json")
            .canonicalize()?;
        assert_eq!(catalog.regions[0].descriptor_path, descriptor);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn catalog_refuses_descriptor_symlinks_escaping_its_payload()
    -> Result<(), Box<dyn std::error::Error>> {
        let (temp, path, input) = fixture()?;
        let digest = write_catalog(&path, &serde_json::to_vec(&input)?)?;
        let payload = path.parent().ok_or("missing fixture payload")?;
        // A sibling with the same name prefix must still fail containment.
        let outside = temp.path().join("installed payload backup");
        fs::create_dir(&outside)?;
        let outside = outside.join("session.json");
        fs::write(&outside, b"descriptor fixture")?;
        let descriptor = payload.join("sessions/southern-california/session.json");
        fs::remove_file(&descriptor)?;
        std::os::unix::fs::symlink(outside, descriptor)?;
        assert!(RegionCatalog::load(&path, &digest).is_err_and(|error| error.contains("outside")));
        Ok(())
    }
}
