use std::{collections::BTreeSet, fmt, str};

use serde::{Deserialize, Serialize};
use time::{
    Date, Month, OffsetDateTime, PrimitiveDateTime, Time, format_description::well_known::Rfc3339,
};

use crate::parser_caller_limits::{
    SELECTED_INVENTORY_MAXIMUM_LINE_BYTES, SELECTED_LARGE_MAXIMUM_INVENTORY_ROWS,
    SELECTED_LARGE_MAXIMUM_RESPONSE_BYTES, SELECTED_STANDARD_MAXIMUM_INVENTORY_ROWS,
    SELECTED_STANDARD_MAXIMUM_RESPONSE_BYTES,
};

pub(crate) const FDSN_CHANNEL_TEXT_HEADER: &str = "#Network|Station|Location|Channel|Latitude|Longitude|Elevation|Depth|Azimuth|Dip|SensorDescription|Scale|ScaleFreq|ScaleUnits|SampleRate|StartTime|EndTime";
pub(crate) const FDSN_CHANNEL_TEXT_FORMAL_HEADER: &str = "#Network|Station|Location|Channel|Latitude|Longitude|Elevation|Depth|Azimuth|Dip|SensorDescription|Scale|ScaleFrequency|ScaleUnits|SampleRate|StartTime|EndTime";
pub(crate) const REGISTERED_CHANNEL_FAMILIES: [&str; 4] = ["BH?", "HH?", "BN?", "HN?"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FdsnErrorDiagnostic {
    pub(crate) kind: String,
    pub(crate) observed_status: u16,
    pub(crate) reason: Option<String>,
    pub(crate) reason_truncated: bool,
}

impl FdsnErrorDiagnostic {
    fn unrecognized(observed_status: u16) -> Self {
        Self {
            kind: "unrecognized_or_unsafe".to_owned(),
            observed_status,
            reason: None,
            reason_truncated: false,
        }
    }
}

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

#[derive(Clone, Copy)]
pub(crate) struct ValidatedEpoch {
    start: OffsetDateTime,
    end: Option<OffsetDateTime>,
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
    let mut rows = Vec::new();
    let mut identities = BTreeSet::new();
    let mut line_number = 0_usize;
    let mut header_seen = false;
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
            if is_channel_text_header(line) {
                if header_seen {
                    return Err(ParseError::new(
                        "duplicate_header",
                        format!("line {line_number} repeats the channel-text header"),
                    ));
                }
                if !rows.is_empty() {
                    return Err(ParseError::new(
                        "header_after_data",
                        format!("line {line_number} contains a header after data"),
                    ));
                }
                header_seen = true;
            }
            continue;
        }
        if !header_seen {
            return Err(ParseError::new(
                "missing_header",
                format!("line {line_number} contains data before a recognized header"),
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
        let epoch = validate_inventory_row(&row, limits).map_err(|error| {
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
            epoch.start.unix_timestamp_nanos(),
            epoch.end.map(OffsetDateTime::unix_timestamp_nanos),
        );
        if !identities.insert(identity) {
            return Err(ParseError::new(
                "duplicate_identity_epoch",
                format!("line {line_number} duplicates an earlier identity and epoch"),
            ));
        }
        rows.push(row);
    }
    if !header_seen {
        return Err(ParseError::new(
            "missing_header",
            "response does not contain a recognized FDSN channel-text header",
        ));
    }
    rows.sort();
    Ok(rows)
}

fn is_channel_text_header(line: &str) -> bool {
    matches!(
        line,
        FDSN_CHANNEL_TEXT_HEADER | FDSN_CHANNEL_TEXT_FORMAL_HEADER
    )
}

pub(crate) fn normalize_fdsn_error(
    bytes: &[u8],
    observed_status: u16,
    maximum_input_bytes: usize,
    maximum_reason_bytes: usize,
) -> FdsnErrorDiagnostic {
    if bytes.len() > maximum_input_bytes || maximum_reason_bytes == 0 {
        return FdsnErrorDiagnostic::unrecognized(observed_status);
    }
    let Ok(text) = str::from_utf8(bytes) else {
        return FdsnErrorDiagnostic::unrecognized(observed_status);
    };
    let Some(line) = text
        .lines()
        .find(|line| !trim_ascii_whitespace(line).is_empty())
    else {
        return FdsnErrorDiagnostic::unrecognized(observed_status);
    };
    let expected_prefix = format!("Error {observed_status}:");
    let Some(raw_reason) = trim_ascii_whitespace(line).strip_prefix(&expected_prefix) else {
        return FdsnErrorDiagnostic::unrecognized(observed_status);
    };
    let raw_reason = trim_ascii_whitespace(raw_reason);
    if raw_reason.is_empty()
        || !raw_reason
            .bytes()
            .all(|byte| byte.is_ascii_whitespace() || is_safe_error_reason_byte(byte))
    {
        return FdsnErrorDiagnostic::unrecognized(observed_status);
    }

    let mut reason = String::with_capacity(raw_reason.len().min(maximum_reason_bytes));
    let mut pending_space = false;
    let mut truncated = false;
    for byte in raw_reason.bytes() {
        if byte.is_ascii_whitespace() {
            pending_space = !reason.is_empty();
            continue;
        }
        if !is_safe_error_reason_byte(byte) {
            return FdsnErrorDiagnostic::unrecognized(observed_status);
        }
        let required = usize::from(pending_space).saturating_add(1);
        if reason.len().saturating_add(required) > maximum_reason_bytes {
            truncated = true;
            break;
        }
        if pending_space {
            reason.push(' ');
            pending_space = false;
        }
        reason.push(char::from(byte));
    }
    if reason.is_empty() {
        return FdsnErrorDiagnostic::unrecognized(observed_status);
    }
    if !truncated {
        truncated = raw_reason
            .bytes()
            .filter(|byte| !byte.is_ascii_whitespace())
            .count()
            > reason
                .bytes()
                .filter(|byte| !byte.is_ascii_whitespace())
                .count();
    }
    FdsnErrorDiagnostic {
        kind: "fdsn_error_first_line".to_owned(),
        observed_status,
        reason: Some(reason),
        reason_truncated: truncated,
    }
}

fn is_safe_error_reason_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b' ' | b'.' | b',' | b'_' | b'-' | b'(' | b')' | b'/' | b'\''
        )
}

fn trim_ascii_whitespace(value: &str) -> &str {
    value.trim_matches(|character: char| character.is_ascii_whitespace())
}

pub(crate) fn validate_inventory_row(
    row: &InventoryRow,
    limits: ParseLimits<'_>,
) -> Result<ValidatedEpoch, ParseError> {
    validate_limits(limits)?;
    validate_identity("network", &row.network, false)?;
    if row.network != limits.expected_network {
        return Err(ParseError::new(
            "unexpected_network",
            "response network does not equal the registered network",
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
    let start = parse_fdsn_utc_timestamp("start_time", &row.start_time)?;
    let end = if row.end_time.is_empty() {
        None
    } else {
        Some(parse_fdsn_utc_timestamp("end_time", &row.end_time)?)
    };
    if end.is_some_and(|end_time| end_time <= start) {
        return Err(ParseError::new(
            "reversed_epoch",
            "end_time must be later than start_time",
        ));
    }
    if start > limits.reference_end || end.is_some_and(|end_time| end_time < limits.reference_start)
    {
        return Err(ParseError::new(
            "epoch_outside_reference_interval",
            "metadata epoch does not overlap the registered reference interval",
        ));
    }
    Ok(ValidatedEpoch { start, end })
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
                "response channel is outside the registered channel families",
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

fn parse_fdsn_utc_timestamp(field: &str, value: &str) -> Result<OffsetDateTime, ParseError> {
    parse_fdsn_utc_timestamp_inner(value).map_err(|()| {
        ParseError::new(
            "invalid_timestamp",
            format!("{field} is not a valid FDSN UTC timestamp"),
        )
    })
}

fn parse_fdsn_utc_timestamp_inner(value: &str) -> Result<OffsetDateTime, ()> {
    let bytes = value.as_bytes();
    let core = if bytes.last() == Some(&b'Z') {
        &bytes[..bytes.len().checked_sub(1).ok_or(())?]
    } else {
        bytes
    };
    if core.len() == 10 {
        if bytes.len() != core.len() {
            return Err(());
        }
        let date = parse_fdsn_date(core)?;
        return Ok(PrimitiveDateTime::new(date, Time::MIDNIGHT).assume_utc());
    }
    if core.len() != 19 && !(21..=26).contains(&core.len()) {
        return Err(());
    }
    if core.get(10) != Some(&b'T')
        || core.get(13) != Some(&b':')
        || core.get(16) != Some(&b':')
        || (core.len() > 19 && core.get(19) != Some(&b'.'))
    {
        return Err(());
    }
    let date = parse_fdsn_date(&core[..10])?;
    let hour = parse_two_digits(&core[11..13])?;
    let minute = parse_two_digits(&core[14..16])?;
    let second = parse_two_digits(&core[17..19])?;
    let mut microsecond = 0_u32;
    if core.len() > 19 {
        for digit in &core[20..] {
            if !digit.is_ascii_digit() {
                return Err(());
            }
            microsecond = microsecond
                .checked_mul(10)
                .and_then(|scaled| scaled.checked_add(u32::from(*digit - b'0')))
                .ok_or(())?;
        }
        for _ in core.len()..26 {
            microsecond = microsecond.checked_mul(10).ok_or(())?;
        }
    }
    let time = Time::from_hms_micro(hour, minute, second, microsecond).map_err(|_| ())?;
    Ok(PrimitiveDateTime::new(date, time).assume_utc())
}

fn parse_fdsn_date(bytes: &[u8]) -> Result<Date, ()> {
    if bytes.len() != 10 || bytes.get(4) != Some(&b'-') || bytes.get(7) != Some(&b'-') {
        return Err(());
    }
    let year = parse_four_digits(&bytes[..4])?;
    let month = Month::try_from(parse_two_digits(&bytes[5..7])?).map_err(|_| ())?;
    let day = parse_two_digits(&bytes[8..10])?;
    Date::from_calendar_date(i32::from(year), month, day).map_err(|_| ())
}

fn parse_two_digits(bytes: &[u8]) -> Result<u8, ()> {
    if bytes.len() != 2 || !bytes.iter().all(u8::is_ascii_digit) {
        return Err(());
    }
    Ok((bytes[0] - b'0') * 10 + (bytes[1] - b'0'))
}

fn parse_four_digits(bytes: &[u8]) -> Result<u16, ()> {
    if bytes.len() != 4 || !bytes.iter().all(u8::is_ascii_digit) {
        return Err(());
    }
    bytes.iter().try_fold(0_u16, |value, digit| {
        value
            .checked_mul(10)
            .and_then(|scaled| scaled.checked_add(u16::from(*digit - b'0')))
            .ok_or(())
    })
}

pub(crate) fn exercise_fuzz_input(data: &[u8]) {
    let status = if data.len() >= 2 {
        u16::from_le_bytes([data[0], data[1]])
    } else {
        400
    };
    let _registered_status_diagnostic = normalize_fdsn_error(data, 400, 16_384, 160);
    let _arbitrary_status_diagnostic = normalize_fdsn_error(data, status, 16_384, 160);
    let start = OffsetDateTime::parse("2026-08-12T00:00:00Z", &Rfc3339);
    let end = OffsetDateTime::parse("2026-08-13T00:00:00Z", &Rfc3339);
    if let (Ok(reference_start), Ok(reference_end)) = (start, end) {
        for profile in [InventoryFuzzProfile::Standard, InventoryFuzzProfile::Large] {
            let _result = parse_channel_text(
                data,
                selected_fuzz_limits(profile, reference_start, reference_end),
            );
        }
        if let Some((profile, decoded)) = decode_selected_response_overbound(data) {
            let _result = parse_channel_text(
                &decoded,
                selected_fuzz_limits(profile, reference_start, reference_end),
            );
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum InventoryFuzzProfile {
    Standard,
    Large,
}

fn selected_fuzz_limits(
    profile: InventoryFuzzProfile,
    reference_start: OffsetDateTime,
    reference_end: OffsetDateTime,
) -> ParseLimits<'static> {
    let (maximum_response_bytes, maximum_rows) = match profile {
        InventoryFuzzProfile::Standard => (
            SELECTED_STANDARD_MAXIMUM_RESPONSE_BYTES,
            SELECTED_STANDARD_MAXIMUM_INVENTORY_ROWS,
        ),
        InventoryFuzzProfile::Large => (
            SELECTED_LARGE_MAXIMUM_RESPONSE_BYTES,
            SELECTED_LARGE_MAXIMUM_INVENTORY_ROWS,
        ),
    };
    ParseLimits {
        expected_network: "NZ",
        channel_families: &REGISTERED_CHANNEL_FAMILIES,
        reference_start,
        reference_end,
        maximum_response_bytes,
        maximum_line_bytes: SELECTED_INVENTORY_MAXIMUM_LINE_BYTES,
        maximum_rows,
    }
}

fn decode_selected_response_overbound(data: &[u8]) -> Option<(InventoryFuzzProfile, Vec<u8>)> {
    let data = data
        .strip_suffix(b"\r\n")
        .or_else(|| data.strip_suffix(b"\n"))
        .unwrap_or(data);
    let (profile, maximum) = match data {
        b"inventory-response-standard-over" => (
            InventoryFuzzProfile::Standard,
            SELECTED_STANDARD_MAXIMUM_RESPONSE_BYTES,
        ),
        b"inventory-response-large-over" => (
            InventoryFuzzProfile::Large,
            SELECTED_LARGE_MAXIMUM_RESPONSE_BYTES,
        ),
        _ => return None,
    };
    let length = maximum.checked_add(1)?;
    let mut decoded = Vec::new();
    decoded.try_reserve_exact(length).ok()?;
    decoded.resize(length, b' ');
    Some((profile, decoded))
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use time::{OffsetDateTime, format_description::well_known::Rfc3339};

    use super::{
        FDSN_CHANNEL_TEXT_FORMAL_HEADER, FDSN_CHANNEL_TEXT_HEADER, InventoryFuzzProfile,
        InventoryRow, ParseLimits, REGISTERED_CHANNEL_FAMILIES, decode_selected_response_overbound,
        normalize_fdsn_error, parse_channel_text, parse_fdsn_utc_timestamp, selected_fuzz_limits,
        validate_inventory_row,
    };
    use crate::parser_caller_limits::{
        SELECTED_LARGE_MAXIMUM_RESPONSE_BYTES, SELECTED_STANDARD_MAXIMUM_RESPONSE_BYTES,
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
            "{network}|{station}|{location}|{channel}|-41.25|174.75|100.0|0.0|0.0|-90.0|Synthetic sensor|1.0|1.0|counts|100.0|2026-01-01T00:00:00|"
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
    fn every_documented_fdsn_time_form_and_formal_header_are_accepted() {
        let bytes = include_bytes!(
            "../../../../tests/fixtures/inventory-compare/fdsn-station-text-forms.txt"
        );
        let rows = parse_channel_text(bytes, limits("NZ")).expect("FDSN forms must parse");
        let observed = rows
            .iter()
            .map(|row| row.start_time.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            observed,
            [
                "2026-01-01",
                "2026-01-02T03:04:05",
                "2026-01-02T03:04:05.1",
                "2026-01-02T03:04:05.12",
                "2026-01-02T03:04:05.123",
                "2026-01-02T03:04:05.1234",
                "2026-01-02T03:04:05.12345",
                "2026-01-02T03:04:05.123456",
            ]
        );
    }

    #[test]
    fn legacy_explicit_z_fixture_form_remains_accepted() {
        let legacy = row("NZ", "SYN01", "00", "HHZ").replacen(
            "2026-01-01T00:00:00|",
            "2026-01-01T00:00:00Z|",
            1,
        );
        let rows = parse_channel_text(&response(&[legacy]), limits("NZ"))
            .expect("historical explicit UTC form must parse");
        assert_eq!(rows[0].start_time, "2026-01-01T00:00:00Z");
    }

    #[test]
    fn bounded_comments_are_ignored_but_headers_remain_exact_and_unique() {
        let with_comments = format!(
            "# synthetic preface\n{FDSN_CHANNEL_TEXT_FORMAL_HEADER}\n{}\n# synthetic trailer\n",
            row("NZ", "SYN01", "00", "HHZ")
        );
        assert_eq!(
            parse_channel_text(with_comments.as_bytes(), limits("NZ"))
                .expect("bounded comments must be ignored")
                .len(),
            1
        );

        let duplicate = format!(
            "{FDSN_CHANNEL_TEXT_HEADER}\n{FDSN_CHANNEL_TEXT_FORMAL_HEADER}\n{}\n",
            row("NZ", "SYN01", "00", "HHZ")
        );
        assert_eq!(
            parse_channel_text(duplicate.as_bytes(), limits("NZ"))
                .expect_err("a repeated recognized header must fail")
                .category(),
            "duplicate_header"
        );
    }

    #[test]
    fn duplicate_identity_epoch_is_rejected() {
        let duplicate = row("NZ", "SYN01", "00", "HHZ");
        let error = parse_channel_text(&response(&[duplicate.clone(), duplicate]), limits("NZ"))
            .expect_err("duplicate must fail");
        assert_eq!(error.category(), "duplicate_identity_epoch");
    }

    #[test]
    fn semantic_timestamp_alias_cannot_bypass_duplicate_policy() {
        let date_only =
            row("NZ", "SYN01", "00", "HHZ").replacen("2026-01-01T00:00:00|", "2026-01-01|", 1);
        let whole_second = row("NZ", "SYN01", "00", "HHZ");
        let error = parse_channel_text(&response(&[date_only, whole_second]), limits("NZ"))
            .expect_err("equivalent timestamp spellings must be duplicates");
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
    fn rejected_identity_values_are_not_copied_into_diagnostics() {
        let wrong_network = response(&[row("NOSECRET", "SYN01", "00", "HHZ")]);
        let error =
            parse_channel_text(&wrong_network, limits("NZ")).expect_err("wrong network must fail");
        assert!(!error.detail.contains("NOSECRET"));

        let wrong_channel = response(&[row("NZ", "SYN01", "00", "ZZZ")]);
        let error =
            parse_channel_text(&wrong_channel, limits("NZ")).expect_err("wrong channel must fail");
        assert!(!error.detail.contains("ZZZ"));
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
            row("NZ", "SYN01", "00", "HHZ").replacen("2026-01-01T00:00:00", "not-a-time", 1);
        assert_eq!(
            parse_channel_text(&response(&[invalid_time]), limits("NZ"))
                .expect_err("invalid time must fail")
                .category(),
            "invalid_timestamp"
        );

        let outside = row("NZ", "SYN01", "00", "HHZ").replacen(
            "2026-01-01T00:00:00|",
            "2026-01-01T00:00:00|2026-02-01T00:00:00",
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
    fn timestamp_rejections_are_exact_and_do_not_copy_values() {
        for value in [
            "2026-01-01Z",
            "2026-01-01T00:00",
            "2026-01-01T00:00:00z",
            "2026-01-01T00:00:00+00:00",
            "2026-01-01T00:00:00-00:00",
            "2026-01-01T00:00:00.1234567",
            "2026-01-01T00:00:00,1",
            "2026-01-01T00:00:60",
            "2026-02-30T00:00:00",
            " 2026-01-01T00:00:00",
            "2026-01-01T00:00:00 ",
        ] {
            let error = parse_fdsn_utc_timestamp("start_time", value)
                .expect_err("unregistered timestamp spelling must fail");
            assert_eq!(error.category(), "invalid_timestamp");
            assert!(!error.detail.contains(value));
        }
    }

    #[test]
    fn reference_interval_overlap_is_inclusive_at_both_boundaries() {
        let ending_at_start = row("NZ", "SYN01", "00", "HHZ").replacen(
            "2026-01-01T00:00:00|",
            "2026-01-01T00:00:00|2026-08-12T00:00:00",
            1,
        );
        parse_channel_text(&response(&[ending_at_start]), limits("NZ"))
            .expect("epoch ending at reference start must overlap");

        let starting_at_end = row("NZ", "SYN02", "00", "HHZ").replacen(
            "2026-01-01T00:00:00|",
            "2026-08-13T00:00:00|",
            1,
        );
        parse_channel_text(&response(&[starting_at_end]), limits("NZ"))
            .expect("epoch starting at reference end must overlap");

        let ending_before_start = row("NZ", "SYN03", "00", "HHZ").replacen(
            "2026-01-01T00:00:00|",
            "2026-01-01T00:00:00|2026-08-11T23:59:59.999999",
            1,
        );
        assert_eq!(
            parse_channel_text(&response(&[ending_before_start]), limits("NZ"))
                .expect_err("epoch ending before reference start must fail")
                .category(),
            "epoch_outside_reference_interval"
        );

        let starting_after_end = row("NZ", "SYN04", "00", "HHZ").replacen(
            "2026-01-01T00:00:00|",
            "2026-08-13T00:00:00.000001|",
            1,
        );
        assert_eq!(
            parse_channel_text(&response(&[starting_after_end]), limits("NZ"))
                .expect_err("epoch starting after reference end must fail")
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
    fn selected_response_byte_ceilings_admit_maximum_and_refuse_maximum_plus_one() {
        for (profile, maximum) in [
            (
                InventoryFuzzProfile::Standard,
                SELECTED_STANDARD_MAXIMUM_RESPONSE_BYTES,
            ),
            (
                InventoryFuzzProfile::Large,
                SELECTED_LARGE_MAXIMUM_RESPONSE_BYTES,
            ),
        ] {
            let directive = match profile {
                InventoryFuzzProfile::Standard => {
                    include_bytes!("../../../../fuzz/corpus/inventory_text/response-standard-over")
                        .as_slice()
                }
                InventoryFuzzProfile::Large => {
                    include_bytes!("../../../../fuzz/corpus/inventory_text/response-large-over")
                        .as_slice()
                }
            };
            let (decoded_profile, bytes) = decode_selected_response_overbound(directive)
                .expect("registered response overbound directive must decode");
            assert_eq!(decoded_profile, profile);
            assert_eq!(bytes.len(), maximum + 1);
            let reference_start = OffsetDateTime::parse("2026-08-12T00:00:00Z", &Rfc3339)
                .expect("registered start timestamp");
            let reference_end = OffsetDateTime::parse("2026-08-13T00:00:00Z", &Rfc3339)
                .expect("registered end timestamp");
            assert_ne!(
                parse_channel_text(
                    &bytes[..maximum],
                    selected_fuzz_limits(profile, reference_start, reference_end),
                )
                .expect_err("blank maximum-sized response must fail semantically")
                .category(),
                "response_too_large"
            );
            assert_eq!(
                parse_channel_text(
                    &bytes,
                    selected_fuzz_limits(profile, reference_start, reference_end),
                )
                .expect_err("maximum-plus-one response must fail admission")
                .category(),
                "response_too_large"
            );
        }
    }

    #[test]
    fn response_overbound_directives_are_exact_and_closed() {
        for input in [
            b"inventory-response-standard".as_slice(),
            b"inventory-response-standard-over-extra".as_slice(),
            b"inventory-response-large".as_slice(),
            b"inventory-response-large-over-extra".as_slice(),
        ] {
            assert!(decode_selected_response_overbound(input).is_none());
        }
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

    proptest! {
        #[test]
        fn arbitrary_documented_fractional_precision_is_accepted(
            fraction in "[0-9]{1,6}",
        ) {
            let value = format!("2026-01-02T03:04:05.{fraction}");
            let parsed = parse_fdsn_utc_timestamp("start_time", &value)
                .map_err(|error| TestCaseError::fail(error.to_string()))?;
            prop_assert_eq!(parsed.offset(), time::UtcOffset::UTC);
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
            start_time: "2026-01-01T00:00:00".to_owned(),
            end_time: String::new(),
        };
        validate_inventory_row(&row, limits("NZ")).expect("valid row must pass");
    }

    #[test]
    fn fdsn_error_normalization_is_bounded_and_first_line_only() {
        let diagnostic = normalize_fdsn_error(
            b"\nError 400: Bad   request.\nRequest: https://example.invalid/?secret\n",
            400,
            16_384,
            160,
        );
        assert_eq!(diagnostic.kind, "fdsn_error_first_line");
        assert_eq!(diagnostic.reason.as_deref(), Some("Bad request."));
        assert!(!diagnostic.reason_truncated);

        let truncated = normalize_fdsn_error(b"Error 400: abcdef", 400, 16_384, 3);
        assert_eq!(truncated.reason.as_deref(), Some("abc"));
        assert!(truncated.reason_truncated);
    }

    #[test]
    fn fdsn_error_normalization_rejects_mismatch_unsafe_and_invalid_bytes() {
        for bytes in [
            b"Error 404: Bad request".as_slice(),
            b"Error 400: https://example.invalid/?query".as_slice(),
            b"Error 400: abcdef?unsafe-after-limit".as_slice(),
            "Error 400: Bad request.\u{00a0}".as_bytes(),
            b"Error 400:".as_slice(),
            &[0xff],
        ] {
            let diagnostic = normalize_fdsn_error(bytes, 400, 16_384, 3);
            assert_eq!(diagnostic.kind, "unrecognized_or_unsafe");
            assert!(diagnostic.reason.is_none());
        }

        let oversized = normalize_fdsn_error(b"Error 400: Bad request", 400, 4, 160);
        assert_eq!(oversized.kind, "unrecognized_or_unsafe");
    }

    proptest! {
        #[test]
        fn arbitrary_error_bytes_never_escape_the_reason_bound(
            bytes in proptest::collection::vec(any::<u8>(), 0..1024),
            status in any::<u16>(),
            limit in 1_usize..256,
        ) {
            let diagnostic = normalize_fdsn_error(&bytes, status, 1024, limit);
            prop_assert!(diagnostic.reason.as_ref().is_none_or(|reason| reason.len() <= limit));
            prop_assert!(diagnostic.reason.as_ref().is_none_or(|reason| reason.bytes().all(super::is_safe_error_reason_byte)));
        }
    }
}
