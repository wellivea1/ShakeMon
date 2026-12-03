//! The public live feeds setup offers per region (ADR-0115).
//!
//! Addresses, protocols and station counts come from the recorded provider
//! inventory of 2026-12-01 (`claude-live-sources-inventory-20261201`), and
//! terms links from the provider decisions (ADR-0002, ADR-0026). One
//! connection per install; the user can turn it off in setup.

/// One region's public real-time feed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Feed {
    /// The region catalog identity this feed serves.
    pub(crate) region_id: &'static str,
    pub(crate) provider: &'static str,
    /// SeedLink host and port.
    pub(crate) address: &'static str,
    pub(crate) protocol: &'static str,
    /// Stations streaming in real time inside the region when inventoried.
    pub(crate) stations: u32,
    pub(crate) inventoried: &'static str,
    /// Where station metadata (StationXML) is published.
    pub(crate) metadata: &'static str,
    /// The provider's terms or service page.
    pub(crate) terms: (&'static str, &'static str),
    /// Required credit and its licence link, when the data carry one.
    pub(crate) credit: Option<(&'static str, &'static str)>,
    /// What the provider asks of users, in one sentence.
    pub(crate) guidance: &'static str,
}

pub(crate) const FEEDS: [Feed; 2] = [
    Feed {
        region_id: "southern-california",
        provider: "EarthScope",
        address: "rtserve.earthscope.org:18500",
        protocol: "SeedLink 4, encrypted (TLS)",
        stations: 119,
        inventoried: "1 Dec 2026",
        metadata: "https://service.earthscope.org/fdsnws/station/1/",
        terms: (
            "EarthScope terms of service",
            "https://www.earthscope.org/terms-of-service/",
        ),
        credit: None,
        guidance: "EarthScope asks for at most five connections per person and does not \
                   promise continuity.",
    },
    Feed {
        region_id: "metropolitan-france",
        provider: "Résif / Epos-France",
        address: "rtserve.resif.fr:18000",
        protocol: "SeedLink 3.1, unencrypted",
        stations: 323,
        inventoried: "1 Dec 2026",
        metadata: "https://ws.resif.fr/fdsnws/station/1/",
        terms: (
            "Epos-France seismology",
            "https://seismology.epos-france.fr",
        ),
        credit: Some((
            "Data: Résif / Epos-France, CC BY 4.0",
            "https://creativecommons.org/licenses/by/4.0/",
        )),
        guidance: "Free to use with credit (CC BY 4.0), under fair use.",
    },
];

/// The feed for a region catalog identity.
pub(crate) fn for_region(region_id: &str) -> Option<&'static Feed> {
    FEEDS.iter().find(|feed| feed.region_id == region_id)
}

/// The saved answer to "Connect to live data". Live data is on unless the
/// user turned it off (ADR-0115).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Choice {
    pub(crate) schema_version: u32,
    pub(crate) connect: bool,
}

impl Choice {
    pub(crate) fn load(path: Option<&std::path::Path>) -> std::io::Result<bool> {
        let Some(path) = path else {
            return Ok(true);
        };
        match crate::setup::load_preference::<Self>(path) {
            Ok(choice) if choice.schema_version == 1 => Ok(choice.connect),
            Ok(_) => Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "Unknown live-data preference version",
            )),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
            Err(error) => Err(error),
        }
    }

    pub(crate) const fn new(connect: bool) -> Self {
        Self {
            schema_version: 1,
            connect,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Choice, FEEDS, for_region};

    #[test]
    fn each_bundled_region_has_one_feed_with_https_links() {
        for region in ["southern-california", "metropolitan-france"] {
            let feed = for_region(region).expect("bundled feed");
            assert!(feed.address.contains(':'));
            assert!(feed.terms.1.starts_with("https://"));
            assert!(feed.metadata.starts_with("https://"));
            assert!(
                feed.credit
                    .is_none_or(|(_, link)| link.starts_with("https://"))
            );
        }
        assert_eq!(FEEDS.len(), 2);
        assert!(for_region("unknown").is_none());
        // France's data carry a credit the app must show.
        assert!(
            for_region("metropolitan-france")
                .and_then(|feed| feed.credit)
                .is_some()
        );
    }

    #[test]
    fn only_an_absent_preference_uses_the_default() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("live-data.json");
        assert!(Choice::load(Some(&path))?);
        crate::setup::save_preference(&path, &Choice::new(false))?;
        assert!(!Choice::load(Some(&path))?);
        for invalid in [r#"{"schema_version":2,"connect":true}"#, ""] {
            std::fs::write(&path, invalid)?;
            assert!(Choice::load(Some(&path)).is_err());
        }
        Ok(())
    }

    #[test]
    fn the_choice_round_trips_and_refuses_unknown_fields() {
        let json = serde_json::to_string(&Choice::new(false)).expect("choice");
        assert_eq!(json, r#"{"schema_version":1,"connect":false}"#);
        assert!(
            serde_json::from_str::<Choice>(r#"{"schema_version":1,"connect":true,"x":1}"#).is_err()
        );
    }
}
