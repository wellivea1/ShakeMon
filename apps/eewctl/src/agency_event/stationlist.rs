//! Bind an archived ShakeMap station list to its exact ComCat product.

use std::{fmt, path::Path};

use anyhow::{Context, Result, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Deserializer, Serialize, de::Error as _};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{identifier, read_bounded_file};

const MAX_STATIONLIST_BYTES: usize = 8 * 1024 * 1024;
const STATIONLIST_CONTENT: &str = "download/stationlist.json";

#[derive(Deserialize)]
struct Catalog {
    properties: Properties,
}

#[derive(Deserialize)]
struct Properties {
    products: Products,
}

#[derive(Deserialize)]
struct Products {
    #[serde(default)]
    shakemap: Vec<ShakeMap>,
}

#[derive(Deserialize)]
struct ShakeMap {
    source: String,
    code: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde(rename = "updateTime")]
    update_time: i64,
    status: String,
    contents: Contents,
}

#[derive(Deserialize)]
struct Contents {
    #[serde(rename = "download/stationlist.json")]
    stationlist: Option<StationListContent>,
}

#[derive(Deserialize, Serialize)]
struct StationListContent {
    url: String,
    #[serde(rename(deserialize = "contentType"))]
    content_type: String,
    length: usize,
    #[serde(rename(deserialize = "lastModified"))]
    last_modified_utc_unix_millis: i64,
    sha256: Option<String>,
}

#[derive(Deserialize)]
struct StationList {
    #[serde(rename = "type")]
    kind: String,
    metadata: StationListMetadata,
    features: Vec<StationFeature>,
}

#[derive(Deserialize)]
struct StationListMetadata {
    eventid: String,
}

#[derive(Deserialize)]
struct StationFeature {
    #[serde(rename = "type")]
    kind: String,
    properties: Station,
}

#[derive(Deserialize)]
struct Station {
    station_type: String,
    #[serde(default, deserialize_with = "summary_value")]
    pga: Option<f64>,
    #[serde(default, deserialize_with = "summary_value")]
    pgv: Option<f64>,
    pgm_from_mmi: Option<Vec<DerivedGroundMotion>>,
}

#[derive(Deserialize)]
struct DerivedGroundMotion {
    name: String,
    value: Option<f64>,
    units: String,
}

fn summary_value<'de, D: Deserializer<'de>>(value: D) -> Result<Option<f64>, D::Error> {
    match Value::deserialize(value)? {
        Value::Null => Ok(None),
        Value::String(text) if text == "null" => Ok(None),
        Value::Number(number) => number
            .as_f64()
            .map(Some)
            .ok_or_else(|| D::Error::custom("invalid ShakeMap summary number")),
        _ => Err(D::Error::custom(
            "expected a ShakeMap number or null summary",
        )),
    }
}

#[derive(Serialize)]
pub(super) struct Inspection {
    evidence_role: &'static str,
    product_source: String,
    product_type: String,
    product_code: String,
    product_updated_utc_unix_millis: i64,
    content: StationListContent,
    content_sha256_hex: String,
    byte_verification: &'static str,
    station_rows: usize,
    macroseismic_rows: usize,
    macroseismic_rows_with_pga_summary: usize,
    macroseismic_rows_with_pgv_summary: usize,
    macroseismic_rows_with_mmi_derived_pga: usize,
    macroseismic_rows_with_mmi_derived_pgv: usize,
    other_station_rows: usize,
    measured_amplitude_admission: &'static str,
}

impl fmt::Display for Inspection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "ShakeMap {}/{} · revision {} (Unix ms UTC) · {} macroseismic rows, {} other rows\n\
             Summaries that match intensity-derived values: PGA {}/{} · PGV {}/{}\n\
             Instrumental amplitude admission: {}",
            self.product_source,
            self.product_code,
            self.product_updated_utc_unix_millis,
            self.macroseismic_rows,
            self.other_station_rows,
            self.macroseismic_rows_with_mmi_derived_pga,
            self.macroseismic_rows_with_pga_summary,
            self.macroseismic_rows_with_mmi_derived_pgv,
            self.macroseismic_rows_with_pgv_summary,
            self.measured_amplitude_admission,
        )
    }
}

pub(super) fn inspect(path: &Path, catalog_bytes: &[u8], event_id: &str) -> Result<Inspection> {
    let bytes = read_bounded_file(path, MAX_STATIONLIST_BYTES, "ShakeMap station list")?;
    let digest = Sha256::digest(&bytes);
    let encoded_digest = STANDARD.encode(digest);
    let catalog: Catalog =
        serde_json::from_slice(catalog_bytes).context("decode ComCat ShakeMap products")?;
    let mut candidates =
        catalog
            .properties
            .products
            .shakemap
            .into_iter()
            .filter_map(|mut product| {
                let content = product.contents.stationlist.take()?;
                (content.sha256.as_deref() == Some(encoded_digest.as_str())
                    && content.length == bytes.len())
                .then_some((product, content))
            });
    let (product, content) = candidates
        .next()
        .context("station list has no exact length and SHA-256 match in the ComCat detail")?;
    ensure!(
        candidates.next().is_none(),
        "station list matches multiple ComCat ShakeMap revisions"
    );
    ensure!(
        product.kind == "shakemap"
            && product.status == "UPDATE"
            && identifier(&product.source)
            && identifier(&product.code)
            && content.content_type == "application/json"
            && content.url
                == format!(
                    "https://earthquake.usgs.gov/product/shakemap/{}/{}/{}/{}",
                    product.code, product.source, product.update_time, STATIONLIST_CONTENT
                ),
        "invalid ComCat ShakeMap product or station list URL"
    );

    let stations: StationList =
        serde_json::from_slice(&bytes).context("decode ShakeMap station list")?;
    ensure!(
        stations.kind == "FeatureCollection" && stations.metadata.eventid == event_id,
        "ShakeMap station list event does not match the ComCat detail"
    );
    let station_rows = stations.features.len();
    let mut macroseismic_rows = 0;
    let mut pga_summary_rows = 0;
    let mut pgv_summary_rows = 0;
    let mut derived_pga_rows = 0;
    let mut derived_pgv_rows = 0;
    for feature in stations.features {
        ensure!(
            feature.kind == "Feature",
            "invalid ShakeMap station feature"
        );
        let station = feature.properties;
        if station.station_type != "macroseismic" {
            continue;
        }
        macroseismic_rows += 1;
        pga_summary_rows += usize::from(station.pga.is_some());
        pgv_summary_rows += usize::from(station.pgv.is_some());
        for (name, units, summary, count) in [
            ("pga", "%g", station.pga, &mut derived_pga_rows),
            ("pgv", "cm/s", station.pgv, &mut derived_pgv_rows),
        ] {
            let has_derived_summary = summary.is_some()
                && station.pgm_from_mmi.iter().flatten().any(|entry| {
                    entry.name == name
                        && entry.units == units
                        && entry.value.map(f64::to_bits) == summary.map(f64::to_bits)
                });
            *count += usize::from(has_derived_summary);
        }
    }
    let other_station_rows = station_rows - macroseismic_rows;
    let measured_amplitude_admission = match (station_rows, other_station_rows) {
        (0, _) => "unavailable_empty_station_list",
        (_, 0) => "unavailable_macroseismic_rows_only",
        _ => "requires_separate_instrumental_admission",
    };
    Ok(Inspection {
        evidence_role: "retrospective_external_shakemap_reference",
        product_source: product.source,
        product_type: product.kind,
        product_code: product.code,
        product_updated_utc_unix_millis: product.update_time,
        content,
        content_sha256_hex: format!("{digest:x}"),
        byte_verification: "matched_comcat_product_content",
        station_rows,
        macroseismic_rows,
        macroseismic_rows_with_pga_summary: pga_summary_rows,
        macroseismic_rows_with_pgv_summary: pgv_summary_rows,
        macroseismic_rows_with_mmi_derived_pga: derived_pga_rows,
        macroseismic_rows_with_mmi_derived_pgv: derived_pgv_rows,
        other_station_rows,
        measured_amplitude_admission,
    })
}
