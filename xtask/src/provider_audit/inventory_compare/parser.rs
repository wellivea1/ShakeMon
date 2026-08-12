use std::{collections::BTreeSet, fmt, str};

use serde::{Deserialize, Serialize};
use time::{OffsetDateTime, UtcOffset, format_description::well_known::Rfc3339};

pub(crate) const FDSN_CHANNEL_TEXT_HEADER: &str = "#Network|Station|Location|Channel|Latitude|Longitude|Elevation|Depth|Azimuth|Dip|SensorDescription|Scale|ScaleFreq|ScaleUnits|SampleRate|StartTime|EndTime";
pub(crate) const REGISTERED_CHANNEL_FAMILIES: [&str; 4] = ["BH?", "HH?", "BN?", "HN?"];

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct InventoryRow {
    pub(crate) network: String,
    pub(crate) station: String,
    pub(crate) location: String,
    pub(crate) channel: String,
    pub(crate) latitude: String,
    pub(crate) longitude: String,
    pub(crate) elevation: String,
    pub(crate) depth: String,
    pub(crate) azimuth: String,
    pub(crate) dip: String,
    pub(crate) sensor_description: String,
    pub(crate) scale: String,
    pub(crate) scale_frequency: String,
    pub(crate) scale_units: String,
    pub(crate) sample_rate: String,
    pub(crate) start_time: String,
    pub(crate) end_time: String,
}

#[derive(Clone, Copy)]
pub(crate) struct ParseLimits<'a> {
    pub(crate) expected_network: &'a str,
    pub(crate) channel_families: &'a [&'a str],
    pub(crate) reference_start: OffsetDateTime,
    pub(crate) reference_end: OffsetDateTime,
    pub(crate) maximum_response_bytes: usize,
    pub(crate) maximum_line_bytes: usize,
    pub(crate) maximum_rows: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParseError {
    category: &'static str,
    detail: String,
}

impl ParseError {
    fn new(category: &'static str, detail: impl Into<String>) -> Self {
        Self {
            category,
            detail: detail.into(),
        }
    }

    pub(crate) fn category(&self) -> &'static str {
        self.category
    }
}

impl fmt::Display for ParseError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.category, self.detail)
    }
}

pub(crate) fn parse_channel_text(
    bytes: &[u8],
    limits: ParseLimits<'_>,
) -> Result<Vec<InventoryRow>, ParseError> {
    validate_limits(limits)?;
    if bytes.len() > limits.maximum_response_bytes {
        return Err(ParseError::new(
            "response_too_large",
            format!(
                "response has {} bytes; maximum is {}",
                bytes.len(),
                limits.maximum_response_bytes
            ),
        ));
    }
    let text = str::from_utf8(bytes)
        .map_err(|_| ParseError::new("invalid_utf8", "response is not valid UTF-8"))?;
    let mut lines = text.split('\n').peekable();
    let raw_header = lines
        .next()
        .ok_or_else(|| ParseError::new("missing_header", "response is empty"))?;
    let header = validate_line(raw_header, 1, limits.maximum_line_bytes)?;
    if header != FDSN_CHANNEL_TEXT_HEADER {
        return Err(ParseError::new(
            "unexpected_header",
            "response does not contain the exact FDSN channel-text header",
        ));
    }

    let mut rows = Vec::new();
    let mut identities = BTreeSet::new();
    let mut line_number = 1_usize;
    while let Some(raw_line) = lines.next() {
        line_number = line_number
            .checked_add(1)
            .ok_or_else(|| ParseError::new("line_count_overflow", "line count overflow"))?;
        let is_final_empty = raw_line.is_empty() && lines.peek().is_none() && text.ends_with('\n');
        if is_final_empty {
            continue;
        }
        let line = validate_line(raw_line, line_number, limits.maximum_line_bytes)?;
        if line.is_empty() {
            return Err(ParseError::new(
                "blank_line",
                format!("line {line_number} is blank before end of response"),
            ));
        }
        if line.starts_with('#') {
            return Err(ParseError::new(
                "trailing_non_data",
                format!("line {line_number} is an unexpected comment or second header"),
            ));
        }
        if rows.len() >= limits.maximum_rows {
            return Err(ParseError::new(
                "row_limit_exceeded",
                format!("response exceeds the {}-row limit", limits.maximum_rows),
            ));
        }
        let fields = line.split('|').collect::<Vec<_>>();
        if fields.len() != 17 {
            return Err(ParseError::new(
                "column_count",
                format!(
                    "line {line_number} has {} columns; expected 17",
                    fields.len()
                ),
            ));
        }
        let row = InventoryRow {
            network: fields[0].to_owned(),
            station: fields[1].to_owned(),
            location: fields[2].to_owned(),
            channel: fields[3].to_owned(),
            latitude: fields[4].to_owned(),
            longitude: fields[5].to_owned(),
            elevation: fields[6].to_owned(),
            depth: fields[7].to_owned(),
            azimuth: fields[8].to_owned(),
            dip: fields[9].to_owned(),
            sensor_description: fields[10].to_owned(),
            scale: fields[11].to_owned(),
            scale_frequency: fields[12].to_owned(),
            scale_units: fields[13].to_owned(),
            sample_rate: fields[14].to_owned(),
            start_time: fields[15].to_owned(),
            end_time: fields[16].to_owned(),
        };
        validate_inventory_row(&row, limits).map_err(|error| {
            ParseError::new(
                error.category(),
                format!("line {line_number}: {}", error.detail),
            )
        })?;
        let identity = (
            row.network.clone(),
            row.station.clone(),
            row.location.clone(),
            row.channel.clone(),
            row.start_time.clone(),
            row.end_time.clone(),
        );
        if !identities.insert(identity) {
            return Err(ParseError::new(
                "duplicate_identity_epoch",
                format!("line {line_number} duplicates an earlier identity and epoch"),
            ));
        }
        rows.push(row);
    }
    rows.sort();
    Ok(rows)
}

pub(crate) fn validate_inventory_row(
    row: &InventoryRow,
    limits: ParseLimits<'_>,
) -> Result<(), ParseError> {
    validate_limits(limits)?;
    validate_identity("network", &row.network, false)?;
    if row.network != limits.expected_network {
        return Err(ParseError::new(
            "unexpected_network",
            format!(
                "network `{}` does not equal registered network `{}`",
                row.network, limits.expected_network
            ),
        ));
    }
    validate_identity("station", &row.station, false)?;
    validate_identity("location", &row.location, true)?;
    validate_identity("channel", &row.channel, false)?;
    let _family = channel_family(&row.channel, limits.channel_families)?;
    parse_bounded_number("latitude", &row.latitude, -90.0, 90.0, true)?;
    parse_bounded_number("longitude", &row.longitude, -180.0, 180.0, true)?;
    parse_finite_number("elevation", &row.elevation)?;
    parse_finite_number("depth", &row.depth)?;
    parse_bounded_number("azimuth", &row.azimuth, 0.0, 360.0, false)?;
    parse_bounded_number("dip", &row.dip, -90.0, 90.0, true)?;
    validate_text("sensor_description", &row.sensor_description)?;
    parse_finite_number("scale", &row.scale)?;
    parse_nonnegative_number("scale_frequency", &row.scale_frequency)?;
    validate_text("scale_units", &row.scale_units)?;
    let sample_rate = parse_finite_number("sample_rate", &row.sample_rate)?;
    if sample_rate <= 0.0 {
        return Err(ParseError::new(
            "invalid_numeric",
            "sample_rate must be greater than zero",
        ));
    }
    let start = parse_utc_timestamp("start_time", &row.start_time)?;
    let end = if row.end_time.is_empty() {
        None
    } else {
        Some(parse_utc_timestamp("end_time", &row.end_time)?)
    };
    if end.is_some_and(|end_time| end_time <= start) {
        return Err(ParseError::new(
            "reversed_epoch",
            "end_time must be later than start_time",
        ));
    }
    if start >= limits.reference_end
        || end.is_some_and(|end_time| end_time <= limits.reference_start)
    {
        return Err(ParseError::new(
            "epoch_outside_reference_interval",
            "metadata epoch does not overlap the registered reference interval",
        ));
    }
    Ok(())
}

pub(crate) fn channel_family<'a>(
    channel: &str,
    families: &'a [&'a str],
) -> Result<&'a str, ParseError> {
    let bytes = channel.as_bytes();
    if bytes.len() != 3
        || !bytes
            .iter()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
    {
        return Err(ParseError::new(
            "invalid_channel_identity",
            "channel must contain exactly three uppercase ASCII letters or digits",
        ));
    }
    families
        .iter()
        .copied()
        .find(|family| {
            let family_bytes = family.as_bytes();
            family_bytes.len() == 3 && family_bytes[2] == b'?' && family_bytes[..2] == bytes[..2]
        })
        .ok_or_else(|| {
            ParseError::new(
                "unrequested_channel",
                format!("channel `{channel}` is outside the registered channel families"),
            )
        })
}

fn validate_limits(limits: ParseLimits<'_>) -> Result<(), ParseError> {
    if limits.maximum_response_bytes == 0
        || limits.maximum_line_bytes == 0
        || limits.maximum_rows == 0
        || limits.reference_end <= limits.reference_start
        || limits.expected_network.is_empty()
        || limits.channel_families.is_empty()
    {
        return Err(ParseError::new(
            "invalid_parser_limits",
            "parser limits are internally inconsistent",
        ));
    }
    Ok(())
}

fn validate_line(
    raw_line: &str,
    line_number: usize,
    maximum_line_bytes: usize,
) -> Result<&str, ParseError> {
    if raw_line.len() > maximum_line_bytes {
        return Err(ParseError::new(
            "line_too_large",
            format!(
                "line {line_number} has {} bytes; maximum is {maximum_line_bytes}",
                raw_line.len()
            ),
        ));
    }
    let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
    if line.contains('\r') {
        return Err(ParseError::new(
            "invalid_line_ending",
            format!("line {line_number} contains an embedded carriage return"),
        ));
    }
    Ok(line)
}

fn validate_identity(field: &str, value: &str, empty_allowed: bool) -> Result<(), ParseError> {
    if (!empty_allowed && value.is_empty())
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && byte != b'|')
    {
        return Err(ParseError::new(
            "invalid_identity",
            format!(
                "{field} must {}contain only visible ASCII characters other than `|`",
                if empty_allowed { "be empty or " } else { "" }
            ),
        ));
    }
    Ok(())
}

fn validate_text(field: &str, value: &str) -> Result<(), ParseError> {
    if value.chars().any(char::is_control) {
        return Err(ParseError::new(
            "invalid_text",
            format!("{field} contains a control character"),
        ));
    }
    Ok(())
}

fn parse_finite_number(field: &str, value: &str) -> Result<f64, ParseError> {
    let parsed = value.parse::<f64>().map_err(|_| {
        ParseError::new("invalid_numeric", format!("{field} is not a valid number"))
    })?;
    if !parsed.is_finite() {
        return Err(ParseError::new(
            "nonfinite_numeric",
            format!("{field} must be finite"),
        ));
    }
    Ok(parsed)
}

fn parse_nonnegative_number(field: &str, value: &str) -> Result<f64, ParseError> {
    let parsed = parse_finite_number(field, value)?;
    if parsed < 0.0 {
        return Err(ParseError::new(
            "invalid_numeric",
            format!("{field} must be nonnegative"),
        ));
    }
    Ok(parsed)
}

fn parse_bounded_number(
    field: &str,
    value: &str,
    minimum: f64,
    maximum: f64,
    inclusive_maximum: bool,
) -> Result<f64, ParseError> {
    let parsed = parse_finite_number(field, value)?;
    let above_maximum = if inclusive_maximum {
        parsed > maximum
    } else {
        parsed >= maximum
    };
    if parsed < minimum || above_maximum {
        return Err(ParseError::new(
            "numeric_out_of_range",
            format!("{field} is outside its valid range"),
        ));
    }
    Ok(parsed)
}

fn parse_utc_timestamp(field: &str, value: &str) -> Result<OffsetDateTime, ParseError> {
    let parsed = OffsetDateTime::parse(value, &Rfc3339).map_err(|_| {
        ParseError::new(
            "invalid_timestamp",
            format!("{field} is not an RFC 3339 timestamp"),
        )
    })?;
    if parsed.offset() != UtcOffset::UTC {
        return Err(ParseError::new(
            "non_utc_timestamp",
            format!("{field} must use the UTC offset"),
        ));
    }
    Ok(parsed)
}

pub(crate) fn exercise_fuzz_input(data: &[u8]) {
    let start = OffsetDateTime::parse("2026-08-12T00:00:00Z", &Rfc3339);
    let end = OffsetDateTime::parse("2026-08-13T00:00:00Z", &Rfc3339);
    if let (Ok(reference_start), Ok(reference_end)) = (start, end) {
        let _result = parse_channel_text(
            data,
            ParseLimits {
                expected_network: "NZ",
                channel_families: &REGISTERED_CHANNEL_FAMILIES,
                reference_start,
                reference_end,
                maximum_response_bytes: 8_388_608,
                maximum_line_bytes: 16_384,
                maximum_rows: 50_000,
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use time::{OffsetDateTime, format_description::well_known::Rfc3339};

    use super::{
        FDSN_CHANNEL_TEXT_HEADER, InventoryRow, ParseLimits, REGISTERED_CHANNEL_FAMILIES,
        parse_channel_text, validate_inventory_row,
    };

    fn limits(network: &'static str) -> ParseLimits<'static> {
        ParseLimits {
            expected_network: network,
            channel_families: &REGISTERED_CHANNEL_FAMILIES,
            reference_start: OffsetDateTime::parse("2026-08-12T00:00:00Z", &Rfc3339)
                .expect("test timestamp must parse"),
            reference_end: OffsetDateTime::parse("2026-08-13T00:00:00Z", &Rfc3339)
                .expect("test timestamp must parse"),
            maximum_response_bytes: 8_388_608,
            maximum_line_bytes: 16_384,
            maximum_rows: 50_000,
        }
    }

    fn row(network: &str, station: &str, location: &str, channel: &str) -> String {
        format!(
            "{network}|{station}|{location}|{channel}|-41.25|174.75|100.0|0.0|0.0|-90.0|Synthetic sensor|1.0|1.0|counts|100.0|2026-01-01T00:00:00Z|"
        )
    }

    fn response(rows: &[String]) -> Vec<u8> {
        let mut response = format!("{FDSN_CHANNEL_TEXT_HEADER}\n");
        for row in rows {
            response.push_str(row);
            response.push('\n');
        }
        response.into_bytes()
    }

    #[test]
    fn exact_bytes_and_unknown_units_are_preserved() {
        let bytes = response(&[row("NZ", "SYN01", "00", "HHZ")]);
        let rows = parse_channel_text(&bytes, limits("NZ")).expect("fixture must parse");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].station, "SYN01");
        assert_eq!(rows[0].scale_units, "counts");
        assert_eq!(rows[0].latitude, "-41.25");
    }

    #[test]
    fn duplicate_identity_epoch_is_rejected() {
        let duplicate = row("NZ", "SYN01", "00", "HHZ");
        let error = parse_channel_text(&response(&[duplicate.clone(), duplicate]), limits("NZ"))
            .expect_err("duplicate must fail");
        assert_eq!(error.category(), "duplicate_identity_epoch");
    }

    #[test]
    fn wrong_network_and_channel_are_rejected() {
        let wrong_network =
            parse_channel_text(&response(&[row("CX", "SYN01", "00", "HHZ")]), limits("NZ"))
                .expect_err("wrong network must fail");
        assert_eq!(wrong_network.category(), "unexpected_network");

        let wrong_channel =
            parse_channel_text(&response(&[row("NZ", "SYN01", "00", "EHZ")]), limits("NZ"))
                .expect_err("wrong channel must fail");
        assert_eq!(wrong_channel.category(), "unrequested_channel");
    }

    #[test]
    fn invalid_numeric_timestamp_and_epoch_are_rejected() {
        let invalid_numeric = row("NZ", "SYN01", "00", "HHZ").replacen("-41.25", "NaN", 1);
        assert_eq!(
            parse_channel_text(&response(&[invalid_numeric]), limits("NZ"))
                .expect_err("nonfinite number must fail")
                .category(),
            "nonfinite_numeric"
        );

        let invalid_time =
            row("NZ", "SYN01", "00", "HHZ").replacen("2026-01-01T00:00:00Z", "not-a-time", 1);
        assert_eq!(
            parse_channel_text(&response(&[invalid_time]), limits("NZ"))
                .expect_err("invalid time must fail")
                .category(),
            "invalid_timestamp"
        );

        let outside = row("NZ", "SYN01", "00", "HHZ").replacen(
            "2026-01-01T00:00:00Z|",
            "2026-01-01T00:00:00Z|2026-02-01T00:00:00Z",
            1,
        );
        assert_eq!(
            parse_channel_text(&response(&[outside]), limits("NZ"))
                .expect_err("non-overlapping epoch must fail")
                .category(),
            "epoch_outside_reference_interval"
        );
    }

    #[test]
    fn malformed_utf8_line_and_column_bounds_are_rejected() {
        assert_eq!(
            parse_channel_text(&[0xff], limits("NZ"))
                .expect_err("invalid UTF-8 must fail")
                .category(),
            "invalid_utf8"
        );

        let mut line_limited = limits("NZ");
        line_limited.maximum_line_bytes = FDSN_CHANNEL_TEXT_HEADER.len() - 1;
        assert_eq!(
            parse_channel_text(FDSN_CHANNEL_TEXT_HEADER.as_bytes(), line_limited)
                .expect_err("oversized header must fail")
                .category(),
            "line_too_large"
        );

        let extra_column = format!("{}|extra", row("NZ", "SYN01", "00", "HHZ"));
        assert_eq!(
            parse_channel_text(&response(&[extra_column]), limits("NZ"))
                .expect_err("extra column must fail")
                .category(),
            "column_count"
        );
    }

    #[test]
    fn row_and_response_limits_are_checked_before_acceptance() {
        let bytes = response(&[
            row("NZ", "SYN01", "00", "HHZ"),
            row("NZ", "SYN02", "00", "HHZ"),
        ]);
        let mut row_limited = limits("NZ");
        row_limited.maximum_rows = 1;
        assert_eq!(
            parse_channel_text(&bytes, row_limited)
                .expect_err("row limit must fail")
                .category(),
            "row_limit_exceeded"
        );

        let mut byte_limited = limits("NZ");
        byte_limited.maximum_response_bytes = bytes.len() - 1;
        assert_eq!(
            parse_channel_text(&bytes, byte_limited)
                .expect_err("byte limit must fail")
                .category(),
            "response_too_large"
        );
    }

    #[test]
    fn canonical_order_is_independent_of_input_order() {
        let first = row("NZ", "SYN02", "00", "HNZ");
        let second = row("NZ", "SYN01", "", "BHZ");
        let rows = parse_channel_text(&response(&[first, second]), limits("NZ"))
            .expect("valid rows must parse");
        assert_eq!(rows[0].station, "SYN01");
        assert_eq!(rows[1].station, "SYN02");
    }

    proptest! {
        #[test]
        fn valid_identity_and_unit_strings_round_trip_exactly(
            station in "[A-Z0-9]{1,6}",
            location in "[A-Z0-9]{0,2}",
            units in "[A-Za-z0-9_/]{0,12}",
        ) {
            let line = row("NZ", &station, &location, "HHZ").replacen("counts", &units, 1);
            let rows = parse_channel_text(&response(&[line]), limits("NZ"))
                .map_err(|error| TestCaseError::fail(error.to_string()))?;
            prop_assert_eq!(&rows[0].station, &station);
            prop_assert_eq!(&rows[0].location, &location);
            prop_assert_eq!(&rows[0].scale_units, &units);
        }
    }

    #[test]
    fn independently_deserialized_rows_receive_the_same_validation() {
        let row = InventoryRow {
            network: "NZ".to_owned(),
            station: "SYN01".to_owned(),
            location: String::new(),
            channel: "HHZ".to_owned(),
            latitude: "-41.25".to_owned(),
            longitude: "174.75".to_owned(),
            elevation: "100.0".to_owned(),
            depth: "0.0".to_owned(),
            azimuth: "0.0".to_owned(),
            dip: "-90.0".to_owned(),
            sensor_description: "Synthetic sensor".to_owned(),
            scale: "1.0".to_owned(),
            scale_frequency: "1.0".to_owned(),
            scale_units: "unknown-unit".to_owned(),
            sample_rate: "100.0".to_owned(),
            start_time: "2026-01-01T00:00:00Z".to_owned(),
            end_time: String::new(),
        };
        validate_inventory_row(&row, limits("NZ")).expect("valid row must pass");
    }
}
