//! Local desktop coverage preferences and the dated display inventory.
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, sync::OnceLock};

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CoverageProvider {
    Earthscope,
    Resif,
}
impl CoverageProvider {
    pub const ALL: [Self; 2] = [Self::Earthscope, Self::Resif];
    pub const fn label(self) -> &'static str {
        match self {
            Self::Earthscope => "EarthScope",
            Self::Resif => "Epos-France / Résif",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum CoveragePreset {
    SouthernCalifornia,
    PacificNorthwest,
    Alaska,
    Hawaii,
    MetropolitanFrance,
    Japan,
}
pub fn extent_contains(
    [west, south, east, north]: [f64; 4],
    longitude: f64,
    latitude: f64,
) -> bool {
    let longitude_inside = if west <= east {
        (west..=east).contains(&longitude)
    } else {
        longitude >= west || longitude <= east
    };
    longitude_inside && (south..=north).contains(&latitude)
}
impl CoveragePreset {
    pub const ALL: [Self; 6] = [
        Self::SouthernCalifornia,
        Self::PacificNorthwest,
        Self::Alaska,
        Self::Hawaii,
        Self::MetropolitanFrance,
        Self::Japan,
    ];
    pub const fn label(self) -> &'static str {
        match self {
            Self::SouthernCalifornia => "Southern California",
            Self::PacificNorthwest => "Pacific Northwest",
            Self::Alaska => "Alaska",
            Self::Hawaii => "Hawaiʻi",
            Self::MetropolitanFrance => "Metropolitan France",
            Self::Japan => "Japan",
        }
    }
    pub const fn extent(self) -> [f64; 4] {
        match self {
            Self::SouthernCalifornia => [-121.2, 31.55, -115.1, 36.4],
            Self::PacificNorthwest => [-126., 41.5, -116., 50.],
            Self::Alaska => [169., 50., -129., 72.],
            Self::Hawaii => [-161., 18.4, -154.5, 22.6],
            Self::MetropolitanFrance => [-5.3, 41.25, 9.65, 51.2],
            Self::Japan => [122., 24., 146.5, 46.],
        }
    }
    pub fn contains(self, station: &CoverageStation) -> bool {
        extent_contains(self.extent(), station.lon, station.lat)
    }
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StationSubscription {
    pub provider: CoverageProvider,
    pub network: String,
    pub station: String,
}

pub struct CoverageStation {
    pub id: StationSubscription,
    pub lat: f64,
    pub lon: f64,
    pub name: &'static str,
    pub search_text: String,
}

pub fn coverage_inventory() -> &'static [CoverageStation] {
    static INVENTORY: OnceLock<Vec<CoverageStation>> = OnceLock::new();
    INVENTORY.get_or_init(|| {
        include_str!("../../../assets/station-coverage/stations.tsv")
            .lines()
            .filter_map(|line| {
                let mut fields = line.splitn(6, '\t');
                let provider = match fields.next()? {
                    "earthscope" => CoverageProvider::Earthscope,
                    "resif" => CoverageProvider::Resif,
                    _ => return None,
                };
                let network = fields.next()?.to_owned();
                let station = fields.next()?.to_owned();
                let lat = fields.next()?.parse().ok()?;
                let lon = fields.next()?.parse().ok()?;
                let name = fields.next().unwrap_or("");
                let search_text = format!("{network}.{station} {name}").to_lowercase();
                Some(CoverageStation {
                    id: StationSubscription {
                        provider,
                        network,
                        station,
                    },
                    lat,
                    lon,
                    name,
                    search_text,
                })
            })
            .collect()
    })
}

/// The existing verified CI strong-motion profile. Final channel/epoch admission
/// is performed by the daemon against the pinned response-level StationXML.
pub const INSTALLED_CI_STATIONS: &[&str] = &[
    "ADO", "BAK", "BAR", "BBR", "BC3", "BEL", "BFS", "CHF", "CIA", "DAN", "DEC", "DGR", "DJJ",
    "EDW2", "FMP", "GMR", "GSC", "HEC", "IKP", "IRM", "ISA", "LRL", "MPM", "MPP", "MUR", "MWC",
    "OSI", "PASC", "PHL", "PLM", "RPV", "RRX", "SBC", "SCI2", "SHO", "SLA", "SMM", "SNCC", "SVD",
    "SWS", "TUQ", "USC", "VES", "VOG", "VTV",
];
impl StationSubscription {
    pub fn in_installed_profile(&self) -> bool {
        self.provider == CoverageProvider::Earthscope
            && self.network == "CI"
            && INSTALLED_CI_STATIONS.contains(&self.station.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StationCoverage {
    pub schema_version: u32,
    pub preset: Option<CoveragePreset>,
    pub stations: BTreeSet<StationSubscription>,
}
impl Default for StationCoverage {
    fn default() -> Self {
        Self::empty()
    }
}
impl StationCoverage {
    pub fn empty() -> Self {
        Self {
            schema_version: 1,
            preset: None,
            stations: BTreeSet::new(),
        }
    }
    pub fn for_preset(preset: CoveragePreset) -> Self {
        Self {
            schema_version: 1,
            preset: Some(preset),
            stations: coverage_inventory()
                .iter()
                .filter(|s| preset.contains(s))
                .map(|s| s.id.clone())
                .collect(),
        }
    }
    pub fn load(path: &std::path::Path) -> std::io::Result<Option<Self>> {
        use std::{
            fs,
            io::{self, Read},
        };
        match fs::symlink_metadata(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Ok(m) if m.file_type().is_file() => {}
            Ok(_) => return Err(io::Error::other("invalid station coverage file")),
            Err(e) => return Err(e),
        }
        let mut bytes = Vec::new();
        fs::File::open(path)?
            .take(2_097_153)
            .read_to_end(&mut bytes)?;
        if bytes.len() > 2_097_152 {
            return Err(io::Error::other("station coverage is too large"));
        }
        let plan: Self = serde_json::from_slice(&bytes)?;
        if !plan.valid() {
            return Err(io::Error::other("invalid station coverage"));
        }
        Ok(Some(plan))
    }

    pub fn valid(&self) -> bool {
        let code = |s: &str| {
            !s.is_empty()
                && s.len() <= 12
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        };
        self.schema_version == 1
            && self.stations.len() <= 8192
            && self
                .stations
                .iter()
                .all(|s| code(&s.network) && code(&s.station))
    }
    /// Shortest longitudinal arc containing the mapped selection.
    pub fn bounds(&self) -> Option<[f64; 4]> {
        let mut longitudes: Vec<f64> = Vec::new();
        let mut south = 90_f64;
        let mut north = -90_f64;
        for site in coverage_inventory()
            .iter()
            .filter(|s| self.stations.contains(&s.id))
        {
            south = south.min(site.lat);
            north = north.max(site.lat);
            longitudes.push(site.lon);
        }
        if longitudes.is_empty() {
            return None;
        }
        longitudes.sort_by(f64::total_cmp);
        let mut gap = longitudes[0] + 360. - longitudes[longitudes.len() - 1];
        let mut begin = 0;
        for (i, pair) in longitudes.windows(2).enumerate() {
            let d = pair[1] - pair[0];
            if d > gap {
                gap = d;
                begin = i + 1;
            }
        }
        Some([
            longitudes[begin],
            south,
            longitudes[(begin + longitudes.len() - 1) % longitudes.len()],
            north,
        ])
    }
    pub fn installed_stations(&self) -> impl Iterator<Item = &str> {
        self.stations
            .iter()
            .filter(|s| s.in_installed_profile())
            .map(|s| s.station.as_str())
    }
    pub fn providers(&self) -> usize {
        CoverageProvider::ALL
            .iter()
            .filter(|p| self.stations.iter().any(|s| s.provider == **p))
            .count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inventory_has_unique_named_sources_and_presets_use_both_sides_of_the_date_line() {
        let rows = coverage_inventory();
        assert_eq!(rows.len(), 4661);
        assert_eq!(
            rows.iter().map(|s| &s.id).collect::<BTreeSet<_>>().len(),
            rows.len()
        );
        assert!(
            rows.iter()
                .all(|s| (-90.0..=90.0).contains(&s.lat) && (-180.0..=180.0).contains(&s.lon))
        );
        let ca = StationCoverage::for_preset(CoveragePreset::SouthernCalifornia);
        assert!(ca.valid() && ca.installed_stations().any(|s| s == "USC"));
        let france = StationCoverage::for_preset(CoveragePreset::MetropolitanFrance);
        assert!(
            france
                .stations
                .iter()
                .any(|s| s.provider == CoverageProvider::Resif)
        );
        assert!(
            rows.iter()
                .any(|s| CoveragePreset::Alaska.contains(s) && s.lon > 0.)
        );
        assert!(
            rows.iter()
                .any(|s| CoveragePreset::Alaska.contains(s) && s.lon < 0.)
        );
    }
}
