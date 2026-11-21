use std::{
    error::Error,
    fs,
    path::Path,
    process::{Command, Output},
};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const FILE: &str = "authored-detail.geojson";
const URL: &str =
    "https://earthquake.usgs.gov/fdsnws/event/1/query?eventid=testfixture&format=geojson";
const RETRIEVAL: &str = "2025-08-04T01:02:03.456789+00:00";

#[test]
fn agency_event_keeps_native_origins_and_their_separate_clocks() -> Result<(), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let bytes = serde_json::to_vec(&detail())?;
    let receipt = receipt(&bytes);
    write_archive(directory.path(), &bytes, &receipt)?;
    let output = inspect(directory.path(), true)?;
    assert!(output.status.success(), "{:?}", output.stderr);
    let view: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(view["schema_version"], "eewctl.provider.comcat-origin/1");
    assert_eq!(view["evidence_role"], "retrospective_agency_reference");
    assert_eq!(view["warning_capability"], false);
    assert!(view["agency_issued_utc"].is_null());
    assert!(view["agency_effective_utc"].is_null());
    assert_eq!(view["catalog_event"]["comcat_event_id"], "testfixture");
    assert_eq!(
        view["catalog_event"]["preferred_origin_utc_unix_millis"],
        -1_000
    );
    assert_eq!(
        view["catalog_event"]["catalog_updated_utc_unix_millis"],
        1_700_000_000_030_i64
    );
    assert_eq!(view["provenance"]["source_url"], URL);
    assert_eq!(view["provenance"]["retrieved_utc"], RETRIEVAL);
    assert_eq!(view["provenance"]["detail_sha256"], receipt["sha256"]);
    let origins = view["origin_revisions"].as_array().ok_or("origin list")?;
    assert_eq!(origins.len(), 2);
    assert_eq!(origins[0]["product_source"], "test");
    assert_eq!(origins[0]["product_code"], "native-origin");
    assert_eq!(origins[0]["agency_event_source"], "original");
    assert_eq!(origins[0]["agency_event_code"], "agency-code");
    assert_eq!(
        origins[0]["reported_origin_utc"],
        "1969-12-31T23:59:59.000Z"
    );
    assert_eq!(
        origins[0]["product_updated_utc_unix_millis"],
        1_700_000_000_012_i64
    );
    assert_eq!(
        origins[0]["quakeml_origin_public_id"],
        "quakeml:authored/origin/1"
    );
    assert_eq!(origins[1]["product_code"], "native-origin");
    assert_eq!(
        origins[1]["product_updated_utc_unix_millis"],
        1_700_000_000_020_i64
    );
    assert!(origins[1]["reported_origin_utc"].is_null());
    assert!(!std::str::from_utf8(&output.stdout)?.contains("ignore-me"));
    assert_eq!(fs::read(directory.path().join(FILE))?, bytes);

    let text = inspect(directory.path(), false)?;
    assert!(text.status.success());
    let text = std::str::from_utf8(&text.stdout)?;
    assert!(text.contains("retrospective agency reference"));
    assert!(text.contains("Separate agency issue and effective times unavailable."));
    Ok(())
}

#[test]
fn agency_event_refuses_mutation_and_conflicting_provenance() -> Result<(), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let mut archive = detail();
    let bytes = serde_json::to_vec(&archive)?;
    let valid_receipt = receipt(&bytes);
    write_archive(directory.path(), &bytes, &valid_receipt)?;

    // Same-length loaded bytes fail the original digest even when JSON still parses.
    let changed = String::from_utf8(bytes.clone())?.replace("agency-code", "agency-fake");
    fs::write(directory.path().join(FILE), changed)?;
    assert_refused(
        directory.path(),
        "does not match its successful discovery receipt",
    )?;

    let mut wrong = valid_receipt.clone();
    wrong["final_url"] = json!("https://earthquake.usgs.gov.evil.invalid/other");
    write_archive(directory.path(), &bytes, &wrong)?;
    assert_refused(
        directory.path(),
        "outside the supported ComCat detail endpoint",
    )?;

    let products = &mut archive["properties"]["products"]["origin"];
    products[1] = products[0].clone();
    let bytes = serde_json::to_vec(&archive)?;
    write_archive(directory.path(), &bytes, &receipt(&bytes))?;
    assert_refused(directory.path(), "duplicate ComCat origin revision")?;
    Ok(())
}

fn detail() -> Value {
    json!({
        "type": "Feature",
        "id": "testfixture",
        "properties": {
            "net": "test",
            "code": "fixture",
            "time": -1000,
            "updated": 1_700_000_000_030_i64,
            "alert": "ignore-me",
            "products": {
                "origin": [
                    {
                        "source": "test",
                        "type": "origin",
                        "code": "native-origin",
                        "updateTime": 1_700_000_000_012_i64,
                        "status": "UPDATE",
                        "properties": {
                            "eventsource": "original",
                            "eventsourcecode": "agency-code",
                            "eventtime": "1969-12-31T23:59:59.000Z",
                            "quakeml-origin-publicid": "quakeml:authored/origin/1"
                        }
                    },
                    {
                        "source": "test",
                        "type": "origin",
                        "code": "native-origin",
                        "updateTime": 1_700_000_000_020_i64,
                        "status": "UPDATE",
                        "properties": {
                            "eventsource": "original",
                            "eventsourcecode": "agency-code"
                        }
                    }
                ],
                "cap": [{"contents": {"capalert.xml": {"url": "https://example.invalid/ignore-me"}}}]
            }
        }
    })
}

fn receipt(bytes: &[u8]) -> Value {
    json!({
        "file": FILE,
        "requested_url": URL,
        "final_url": URL,
        "http": 200,
        "bytes": bytes.len(),
        "sha256": format!("{:x}", Sha256::digest(bytes)),
        "retrieved_utc": RETRIEVAL
    })
}

fn write_archive(directory: &Path, bytes: &[u8], receipt: &Value) -> std::io::Result<()> {
    fs::write(directory.join(FILE), bytes)?;
    fs::write(
        directory.join("discovery.json"),
        serde_json::to_vec(&[receipt])?,
    )
}

fn inspect(directory: &Path, json: bool) -> std::io::Result<Output> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_eewctl"));
    if json {
        command.arg("--json");
    }
    command
        .args(["provider", "agency-event", "--comcat-detail"])
        .arg(directory.join(FILE))
        .arg("--discovery-receipt")
        .arg(directory.join("discovery.json"))
        .output()
}

fn assert_refused(directory: &Path, reason: &str) -> Result<(), Box<dyn Error>> {
    let output = inspect(directory, true)?;
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(std::str::from_utf8(&output.stderr)?.contains(reason));
    Ok(())
}
