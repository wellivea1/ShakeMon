//! Frozen calendar/wire expectations for replacing the date implementation.
//! These authored cases do not select scientific metadata conventions.

use std::error::Error;

use stationxml_rs::{Fdsn, Inventory, read_from_str, write_to_string};

fn inventory(timestamp: &str) -> Result<Inventory, Box<dyn Error>> {
    Ok(read_from_str(&format!(
        r#"<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.1"><Source>Authored timestamp conformance</Source><Created>{timestamp}</Created></FDSNStationXML>"#
    ))?)
}

#[test]
fn original_utc_instants_json_precision_and_whole_second_xml_remain_exact()
-> Result<(), Box<dyn Error>> {
    let cases = [
        (
            "2000-01-01T00:00:00Z",
            946_684_800_000_000_000_i128,
            "2000-01-01T00:00:00Z",
            "2000-01-01T00:00:00Z",
        ),
        (
            "2000-01-01T00:00:00.1+01:00",
            946_681_200_100_000_000,
            "1999-12-31T23:00:00.100Z",
            "1999-12-31T23:00:00Z",
        ),
        (
            "2000-01-01T00:00:00.123456789-07:30",
            946_711_800_123_456_789,
            "2000-01-01T07:30:00.123456789Z",
            "2000-01-01T07:30:00Z",
        ),
        (
            "1900-01-01T00:00:00Z",
            -2_208_988_800_000_000_000,
            "1900-01-01T00:00:00Z",
            "1900-01-01T00:00:00Z",
        ),
        (
            "9999-12-31T23:59:59.000000001Z",
            253_402_300_799_000_000_001,
            "9999-12-31T23:59:59.000000001Z",
            "9999-12-31T23:59:59Z",
        ),
        (
            "2016-12-31T23:59:60Z",
            1_483_228_800_000_000_000,
            "2016-12-31T23:59:60Z",
            "2016-12-31T23:59:60Z",
        ),
        (
            "2016-12-31T23:59:60.123456789Z",
            1_483_228_800_123_456_789,
            "2016-12-31T23:59:60.123456789Z",
            "2016-12-31T23:59:60Z",
        ),
        (
            "2000-01-01T00:00:00.123456789999Z",
            946_684_800_123_456_789,
            "2000-01-01T00:00:00.123456789Z",
            "2000-01-01T00:00:00Z",
        ),
        (
            "2000-01-01T00:00:00.000001",
            946_684_800_000_001_000,
            "2000-01-01T00:00:00.000001Z",
            "2000-01-01T00:00:00Z",
        ),
        (
            "2000-01-01t00:00:00z",
            946_684_800_000_000_000,
            "2000-01-01T00:00:00Z",
            "2000-01-01T00:00:00Z",
        ),
    ];
    for (input, expected_nanos, expected_json, expected_xml) in cases {
        let decoded = inventory(input)?;
        let created = decoded.created.as_ref().ok_or("created timestamp")?;
        let nanos = created.unix_timestamp_nanos();
        assert_eq!(nanos, expected_nanos, "{input}");
        assert_eq!(
            serde_json::to_value(created)?,
            serde_json::json!(expected_json),
            "{input}"
        );
        let serialized = serde_json::to_value(&decoded)?;
        assert_eq!(
            serde_json::from_value::<Inventory>(serialized)?,
            decoded,
            "{input}"
        );
        assert!(
            write_to_string::<Fdsn>(&decoded)?
                .contains(&format!("<Created>{expected_xml}</Created>")),
            "{input}"
        );
    }
    Ok(())
}

#[test]
fn unsupported_calendar_and_clock_fields_remain_refused() {
    for input in [
        "2001-02-29T00:00:00Z",
        "2000-13-01T00:00:00Z",
        "2000-01-01T24:00:00Z",
        "2000-01-01T00:00:61Z",
        "not-a-date",
    ] {
        assert!(inventory(input).is_err(), "{input}");
    }
}

#[test]
fn an_unrepresentable_utc_conversion_returns_an_error_without_panicking() {
    let result = std::panic::catch_unwind(|| inventory("9999-12-31T23:59:59-23:59"));
    assert!(matches!(result, Ok(Err(_))));
}
