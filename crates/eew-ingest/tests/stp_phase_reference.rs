//! Exact STP references checked against independent Python parsing.
#![allow(clippy::expect_used)]
use std::{
    error::Error,
    fs,
    path::{Path, PathBuf},
};

use eew_ingest::stp_phase::{MAX_STP_PHASE_BYTES, StpPhaseError, parse_stp_phase};
use serde_json::Value;

fn check_case(case: &Value, base: &Path) -> Result<usize, Box<dyn Error>> {
    let path = PathBuf::from(case["path"].as_str().ok_or("missing case path")?);
    let path = if path.is_absolute() {
        path
    } else {
        base.join(path)
    };
    let bytes = fs::read(path)?;
    let parsed = parse_stp_phase(&bytes)?;
    assert_eq!(parsed.raw_sha256.to_hex(), case["sha256"]);
    let event = &case["event"];
    assert_eq!(parsed.event.event_id, event["event_id"]);
    assert_eq!(parsed.event.origin_text, event["origin_text"]);
    assert_eq!(
        parsed.event.origin_utc.unix_nanos(),
        event["origin_unix_nanos"]
    );
    assert_eq!(parsed.event.raw_row, event["raw_row"]);
    assert_eq!(parsed.event.line_number, event["line_number"]);
    assert_eq!(serde_json::to_value(&parsed.event.fields)?, event["fields"]);
    let expected = case["observations"]
        .as_array()
        .ok_or("missing observations")?;
    assert_eq!(parsed.observations.len(), expected.len());
    for (actual, expected) in parsed.observations.iter().zip(expected) {
        assert_eq!(actual.reference_id.to_hex(), expected["reference_id"]);
        assert_eq!(
            actual.arrival_utc.unix_nanos(),
            expected["arrival_unix_nanos"]
        );
        assert_eq!(actual.line_number, expected["line_number"]);
        for (field, text) in [
            ("network", &actual.network),
            ("station", &actual.station),
            ("channel", &actual.channel),
            ("location", &actual.location),
            ("raw_location", &actual.raw_location),
            ("detailed_phase", &actual.detailed_phase),
            ("polarity", &actual.polarity),
            ("onset_code", &actual.onset_code),
            ("provider_quality", &actual.provider_quality),
            ("latitude_text", &actual.latitude_text),
            ("longitude_text", &actual.longitude_text),
            ("elevation_text", &actual.elevation_text),
            ("epicentral_distance_text", &actual.epicentral_distance_text),
            ("offset_seconds", &actual.offset_seconds),
            ("raw_row", &actual.raw_row),
        ] {
            assert_eq!(text, &expected[field], "{field}");
        }
        assert_eq!(
            actual.source.canonical(),
            format!(
                "FDSN:{}_{}_{}_{}_{}_{}",
                actual.network,
                actual.station,
                actual.location,
                &actual.channel[0..1],
                &actual.channel[1..2],
                &actual.channel[2..3]
            )
        );
    }
    Ok(parsed.observations.len())
}

#[test]
fn authored_current_and_legacy_match_python_reference() -> Result<(), Box<dyn Error>> {
    let base =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/stp-phase-reference");
    let cases: Vec<Value> = serde_json::from_slice(&fs::read(base.join("expected.json"))?)?;
    let mut rows = 0;
    for case in &cases {
        rows += check_case(case, &base)?;
    }
    assert_eq!(rows, 4);
    Ok(())
}

const HEADER: &str = "700001 eq l 2000/01/01,00:00:00.003 34.0 -118.0 10.0 1.2 l 1.0";
const ROW: &str = "CI AAA HHZ 00 34.0 -118.0 100.0 P c. i 0.8 3.0 0.072";

#[test]
fn malformed_inputs_refuse_complete_files_without_payload_in_errors() {
    for row in [
        ROW.replace("HHZ", "HHZZ"),
        ROW.replace("0.8", "NaN"),
        ROW.replace("0.8", "1.01"),
        ROW.replace("34.0", "91"),
        ROW.replace("-118.0", "-181"),
        ROW.replace("0.072", "0.0000000001"),
        ROW.replace("0.072", "1e-3"),
        ROW.replace("0.072", "1."),
        ROW.replace("0.072", "9223372036.854775808"),
        ROW.replace("CI AAA", "CI AAA!"),
        ROW.replace("CI AAA", "CI AA_A"),
        format!("{ROW} extra"),
    ] {
        let bytes = format!("{HEADER}\n{ROW}\n{row}");
        let error =
            parse_stp_phase(bytes.as_bytes()).expect_err("complete invalid input must refuse");
        assert!(!error.to_string().contains("AAA"));
        assert!(!error.to_string().contains(ROW));
    }
    for origin in [
        "2000/02/30,00:00:00",
        "2000/01/01,00:00:60",
        "1969/12/31,23:59:59",
        "2100/01/01,00:00:00.000000001",
        "2000/01/01,24:00:00",
        "2000/01/01,00:00:00.1234567891",
    ] {
        assert!(
            parse_stp_phase(HEADER.replace("2000/01/01,00:00:00.003", origin).as_bytes()).is_err()
        );
    }
    assert_eq!(parse_stp_phase(b"\xff"), Err(StpPhaseError::InvalidText));
    assert_eq!(parse_stp_phase(b"\0"), Err(StpPhaseError::InvalidText));
    assert_eq!(parse_stp_phase(b"\n\t"), Err(StpPhaseError::Empty));
}

#[test]
fn exact_signed_time_duplicates_and_boundaries() -> Result<(), Box<dyn Error>> {
    let parsed = parse_stp_phase(format!("{HEADER}\n{ROW}\n{ROW}").as_bytes())?;
    assert_eq!(parsed.observations.len(), 2);
    assert_eq!(
        parsed.observations[0].arrival_utc,
        parsed.observations[1].arrival_utc
    );
    assert_ne!(
        parsed.observations[0].reference_id,
        parsed.observations[1].reference_id
    );
    let zero = ROW.replace("0.072", "-0.000000000000");
    let parsed = parse_stp_phase(format!("{HEADER}\n{zero}").as_bytes())?;
    assert_eq!(parsed.observations[0].arrival_utc, parsed.event.origin_utc);
    let mut exact_bound = HEADER.as_bytes().to_vec();
    exact_bound.resize(MAX_STP_PHASE_BYTES, b' ');
    assert!(parse_stp_phase(&exact_bound).is_ok());
    exact_bound.push(b' ');
    assert!(matches!(
        parse_stp_phase(&exact_bound),
        Err(StpPhaseError::TooLarge { .. })
    ));
    for offset in ["-9223372036.854775808", "9223372036.854775807"] {
        let parsed =
            parse_stp_phase(format!("{HEADER}\n{}", ROW.replace("0.072", offset)).as_bytes());
        assert!(matches!(
            parsed,
            Err(StpPhaseError::InvalidField {
                field: "arrival UTC",
                ..
            })
        ));
    }
    Ok(())
}

#[test]
#[ignore = "requires explicitly supplied permitted development references; no provider contact"]
fn permitted_natural_phase_files_match_python_reference() -> Result<(), Box<dyn Error>> {
    let path = PathBuf::from(std::env::var("EEW_STP_CONFORMANCE_MANIFEST")?);
    let cases: Vec<Value> = serde_json::from_slice(&fs::read(&path)?)?;
    if cases.is_empty() {
        return Err("no natural references supplied".into());
    }
    let mut count = 0;
    for case in &cases {
        count += check_case(case, path.parent().ok_or("manifest has no parent")?)?;
    }
    if count == 0 {
        return Err("natural references have no observations".into());
    }
    Ok(())
}
