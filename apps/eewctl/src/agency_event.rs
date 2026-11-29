//! Offline inspection of native ComCat origin product metadata.

use std::{collections::BTreeSet, path::Path};

use anyhow::{Context, Result, ensure};
use eew_domain::ContentHash;
use eew_protocol::{ProtocolTimestamp, Sha256Hex};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use crate::{CommandStatus, read_bounded_file, write_output};

mod stationlist;

const MAX_DETAIL_BYTES: usize = 4 * 1024 * 1024;
const MAX_DISCOVERY_BYTES: usize = 128 * 1024;

#[derive(Deserialize)]
struct Discovery {
    file: String,
    requested_url: String,
    final_url: String,
    http: u16,
    bytes: usize,
    sha256: Sha256Hex,
    retrieved_utc: String,
}

#[derive(Deserialize)]
struct Detail {
    #[serde(rename = "type")]
    kind: String,
    id: String,
    properties: EventProperties,
}

#[derive(Deserialize)]
struct EventProperties {
    net: String,
    code: String,
    time: i64,
    updated: i64,
    products: EventProducts,
}

#[derive(Deserialize)]
struct EventProducts {
    origin: Vec<OriginProduct>,
}

#[derive(Deserialize)]
struct OriginProduct {
    source: String,
    #[serde(rename = "type")]
    kind: String,
    code: String,
    #[serde(rename = "updateTime")]
    update_time: i64,
    status: String,
    #[serde(default)]
    properties: OriginProperties,
}

#[derive(Default, Deserialize)]
struct OriginProperties {
    eventsource: Option<String>,
    eventsourcecode: Option<String>,
    eventtime: Option<String>,
    #[serde(rename = "quakeml-publicid")]
    event_public_id: Option<String>,
    #[serde(rename = "quakeml-origin-publicid")]
    origin_public_id: Option<String>,
    #[serde(rename = "eventParametersPublicID")]
    parameters_public_id: Option<String>,
}

pub(super) fn run(
    json: bool,
    detail_path: &Path,
    discovery_path: &Path,
    stationlist_path: Option<&Path>,
) -> Result<CommandStatus> {
    let filename = detail_path
        .file_name()
        .and_then(|name| name.to_str())
        .context("invalid ComCat detail filename")?;
    let discovery_bytes =
        read_bounded_file(discovery_path, MAX_DISCOVERY_BYTES, "discovery receipt")?;
    let discoveries: Vec<Discovery> =
        serde_json::from_slice(&discovery_bytes).context("decode discovery receipt")?;
    let mut matches = discoveries.iter().filter(|record| record.file == filename);
    let discovery = matches
        .next()
        .context("ComCat detail discovery entry absent")?;
    ensure!(matches.next().is_none(), "ambiguous detail discovery entry");
    let detail_bytes = read_bounded_file(detail_path, MAX_DETAIL_BYTES, "ComCat detail")?;
    let detail_digest = Sha256Hex::from_content_hash(ContentHash::from_bytes(
        Sha256::digest(&detail_bytes).into(),
    ));
    ensure!(
        discovery.http == 200
            && detail_bytes.len() == discovery.bytes
            && detail_digest == discovery.sha256,
        "ComCat detail does not match its successful discovery receipt"
    );
    ProtocolTimestamp::parse(&discovery.retrieved_utc)
        .context("invalid discovery retrieval UTC")?;

    let detail: Detail = serde_json::from_slice(&detail_bytes).context("decode ComCat detail")?;
    let event = &detail.properties;
    ensure!(
        detail.kind == "Feature"
            && identifier(&detail.id)
            && identifier(&event.net)
            && identifier(&event.code)
            && detail.id == format!("{}{}", event.net, event.code)
            && !event.products.origin.is_empty(),
        "invalid ComCat detail event identity or missing origin products"
    );
    let source_url = format!(
        "https://earthquake.usgs.gov/fdsnws/event/1/query?eventid={}&format=geojson",
        detail.id
    );
    ensure!(
        discovery.requested_url == source_url && discovery.final_url == source_url,
        "discovery receipt is outside the supported ComCat detail endpoint"
    );

    let mut identities = BTreeSet::new();
    let mut origins = Vec::new();
    for product in &event.products.origin {
        let origin = &product.properties;
        ensure!(
            product.kind == "origin"
                && identifier(&product.source)
                && identifier(&product.code)
                && matches!(product.status.as_str(), "UPDATE" | "DELETE")
                && identities.insert((&product.source, &product.code, product.update_time)),
            "invalid or duplicate ComCat origin revision"
        );
        match (&origin.eventsource, &origin.eventsourcecode) {
            (Some(source), Some(code)) if identifier(source) && identifier(code) => (),
            (None, None) if product.status == "DELETE" => (),
            _ => anyhow::bail!("invalid or missing agency origin event identity"),
        }
        if let Some(text) = &origin.eventtime {
            let time =
                OffsetDateTime::parse(text, &Rfc3339).context("invalid reported origin UTC")?;
            ensure!(time.offset().is_utc(), "reported origin time must be UTC");
        }
        origins.push(json!({
            "product_source": product.source,
            "product_type": product.kind,
            "product_code": product.code,
            "product_updated_utc_unix_millis": product.update_time,
            "product_status": product.status,
            "agency_event_source": origin.eventsource,
            "agency_event_code": origin.eventsourcecode,
            "reported_origin_utc": origin.eventtime,
            "quakeml_event_public_id": origin.event_public_id,
            "quakeml_origin_public_id": origin.origin_public_id,
            "quakeml_event_parameters_public_id": origin.parameters_public_id,
        }));
    }

    let stationlist = stationlist_path
        .map(|path| stationlist::inspect(path, &detail_bytes, &detail.id))
        .transpose()?;
    let mut result = json!({
        "schema_version": "eewctl.provider.comcat-origin/1",
        "evidence_role": "retrospective_agency_reference",
        "provenance": {
            "catalog": "USGS ComCat",
            "source_url": source_url,
            "retrieved_utc": discovery.retrieved_utc,
            "detail_bytes": discovery.bytes,
            "detail_sha256": discovery.sha256,
            "discovery_receipt_sha256": format!("{:x}", Sha256::digest(&discovery_bytes)),
            "byte_verification": "local_discovery_receipt_match",
        },
        "catalog_event": {
            "comcat_event_id": detail.id,
            "comcat_network": event.net,
            "comcat_event_code": event.code,
            "preferred_origin_utc_unix_millis": event.time,
            "catalog_updated_utc_unix_millis": event.updated,
        },
        "origin_revisions": origins,
        "agency_issued_utc": null,
        "agency_effective_utc": null,
        "warning_capability": false,
    });
    if let Some(stationlist) = &stationlist {
        result["shakemap_stationlist"] = serde_json::to_value(stationlist)?;
    }
    write_output(json, &result, || {
        let mut lines = format!(
            "USGS ComCat event {} · retrospective agency reference\n\
             {} · retrieved {} · SHA-256 {}\n\
             Catalog origin {} and catalog update {} (Unix ms UTC)",
            detail.id,
            source_url,
            discovery.retrieved_utc,
            discovery.sha256,
            event.time,
            event.updated,
        );
        for product in &event.products.origin {
            let origin = &product.properties;
            lines.push_str(&format!(
                "\nOrigin {}/{} · {} · revision {} (Unix ms UTC) · agency event {}/{} · origin UTC {}",
                product.source,
                product.code,
                product.status,
                product.update_time,
                origin.eventsource.as_deref().unwrap_or("unavailable"),
                origin.eventsourcecode.as_deref().unwrap_or("unavailable"),
                origin.eventtime.as_deref().unwrap_or("unavailable"),
            ));
        }
        lines.push_str(
            "\nSeparate agency issue and effective times unavailable. Warning capability disabled.",
        );
        if let Some(stationlist) = &stationlist {
            lines.push_str(&format!("\n{stationlist}"));
        }
        lines
    })?;
    Ok(CommandStatus::Success)
}

fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
}
