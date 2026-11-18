//! Retrospective, discrete station observations from the JMA intensity bulletin.
use crate::{ProductError, geometry::GeoPoint};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const SCHEMA: &str = "eew.reference.jma-station-intensities/1";
pub const PRODUCT_ID: &str = "review.jma.station-intensities";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Class {
    #[serde(rename = "1")]
    One,
    #[serde(rename = "2")]
    Two,
    #[serde(rename = "3")]
    Three,
    #[serde(rename = "4")]
    Four,
    #[serde(rename = "5 lower")]
    FiveLower,
    #[serde(rename = "5 upper")]
    FiveUpper,
    #[serde(rename = "6 lower")]
    SixLower,
    #[serde(rename = "6 upper")]
    SixUpper,
    #[serde(rename = "7")]
    Seven,
}

impl Class {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::One => "1",
            Self::Two => "2",
            Self::Three => "3",
            Self::Four => "4",
            Self::FiveLower => "5 lower",
            Self::FiveUpper => "5 upper",
            Self::SixLower => "6 lower",
            Self::SixUpper => "6 upper",
            Self::Seven => "7",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Station {
    pub code: String,
    pub name: String,
    pub latitude_deg: f64,
    pub longitude_deg: f64,
    pub class: Class,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bulletin {
    pub schema_version: String,
    pub catalog_event_id: String,
    pub bulletin_sha256: String,
    pub station_epochs_sha256: String,
    pub stations: Vec<Station>,
}

impl Bulletin {
    pub fn validate(&self) -> Result<(), ProductError> {
        let digest = |s: &str| {
            s.len() == 64
                && s.bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        };
        if self.schema_version != SCHEMA
            || self.catalog_event_id.is_empty()
            || self.catalog_event_id.len() > 256
            || !digest(&self.bulletin_sha256)
            || !digest(&self.station_epochs_sha256)
            || self.stations.is_empty()
            || self.stations.len() > 8192
        {
            return Err(ProductError::invalid(
                "JMA bulletin",
                "invalid schema, event, input hashes or station count",
            ));
        }
        let mut codes = BTreeSet::new();
        for station in &self.stations {
            GeoPoint::new(station.latitude_deg, station.longitude_deg, 0.0)?;
            if station.code.len() != 7
                || !station.code.bytes().all(|b| b.is_ascii_digit())
                || !codes.insert(&station.code)
                || station.name.trim().is_empty()
                || station.name.len() > 256
                || station.name.chars().any(char::is_control)
            {
                return Err(ProductError::invalid(
                    "JMA station",
                    "invalid or duplicate code, or invalid name",
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_bad_coordinates_duplicate_stations_and_invented_intensity_classes() {
        let raw = serde_json::json!({"schema_version":SCHEMA,"catalog_event_id":"event.one","bulletin_sha256":"a".repeat(64),"station_epochs_sha256":"b".repeat(64),
            "stations":[{"code":"1234567","name":"試験","latitude_deg":35.0,"longitude_deg":139.0,"class":"5 lower"}]});
        let mut data: Bulletin = serde_json::from_value(raw.clone()).unwrap();
        assert!(data.validate().is_ok());
        data.stations.push(data.stations[0].clone());
        assert!(data.validate().is_err());
        data.stations.pop();
        data.stations[0].latitude_deg = 91.0;
        assert!(data.validate().is_err());
        let mut bad = raw;
        bad["stations"][0]["class"] = serde_json::json!("5.6");
        assert!(serde_json::from_value::<Bulletin>(bad).is_err());
    }
}
