//! Bounded SCEDC STP phase references, kept separate from inferred system picks.
//!
//! Arrival UTC is the file's own header origin plus its exact decimal offset.
//! Provider quality is retained verbatim, not interpreted as a probability or
//! time uncertainty. These retrospective files contain no receipt/availability
//! clock; a consumer must declare any modeled availability separately.

use eew_domain::{ContentHash, SourceIdentity, UtcTimestamp};
use sha2::{Digest, Sha256};
use time::{Date, Month, PrimitiveDateTime, Time};

/// Same bounded development file size used by the independent Python reader.
pub const MAX_STP_PHASE_BYTES: usize = 262_144;
/// Maximum observations in one file (also the historical-session total limit).
pub const MAX_STP_PHASE_OBSERVATIONS: usize = 10_000;

/// Original provider header. Numeric metadata remains in `fields` unchanged.
#[derive(Clone, Debug, PartialEq)]
pub struct StpEventReference {
    pub event_id: String,
    pub origin_text: String,
    pub origin_utc: UtcTimestamp,
    pub fields: Vec<String>,
    pub raw_row: String,
    pub line_number: usize,
}

/// One uncertain external phase row, never a system-produced pick.
#[derive(Clone, Debug, PartialEq)]
pub struct StpPhaseObservation {
    /// SHA-256 of `file_sha256:original_line_number`, matching the Python reader.
    pub reference_id: ContentHash,
    pub source: SourceIdentity,
    pub network: String,
    pub station: String,
    pub channel: String,
    pub location: String,
    pub raw_location: String,
    pub detailed_phase: String,
    pub polarity: String,
    pub onset_code: String,
    pub provider_quality: String,
    pub latitude_text: String,
    pub longitude_text: String,
    pub elevation_text: String,
    pub epicentral_distance_text: String,
    pub offset_seconds: String,
    pub arrival_utc: UtcTimestamp,
    pub raw_row: String,
    pub line_number: usize,
}

/// Parsed references bound to the original complete byte identity.
#[derive(Clone, Debug, PartialEq)]
pub struct StpPhaseFile {
    pub raw_sha256: ContentHash,
    pub event: StpEventReference,
    pub observations: Vec<StpPhaseObservation>,
}

/// A value-free format, time, identity or resource refusal.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum StpPhaseError {
    #[error("STP phase file is {observed} bytes, over {maximum}")]
    TooLarge { observed: usize, maximum: usize },
    #[error("STP phase file is not ASCII text")]
    InvalidText,
    #[error("STP phase file has no event header")]
    Empty,
    #[error("STP phase file has more than {maximum} observations")]
    TooManyObservations { maximum: usize },
    #[error("STP line {line} has an unsupported column count")]
    ColumnCount { line: usize },
    #[error("STP line {line} has invalid {field}: {reason}")]
    InvalidField {
        line: usize,
        field: &'static str,
        reason: &'static str,
    },
}

fn invalid(line: usize, field: &'static str, reason: &'static str) -> StpPhaseError {
    StpPhaseError::InvalidField {
        line,
        field,
        reason,
    }
}

fn number(text: &str, line: usize, field: &'static str) -> Result<f64, StpPhaseError> {
    text.parse::<f64>()
        .ok()
        .filter(|value| value.is_finite() && text.len() <= 64)
        .ok_or_else(|| invalid(line, field, "expected bounded finite decimal metadata"))
}

fn decimal_nanos(text: &str, line: usize) -> Result<i64, StpPhaseError> {
    let bad = || {
        invalid(
            line,
            "decimal time",
            "expected exact signed i64 nanoseconds",
        )
    };
    if text.is_empty() || text.len() > 64 {
        return Err(bad());
    }
    let negative = text.starts_with('-');
    let unsigned = text.strip_prefix(['-', '+']).unwrap_or(text);
    let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    if whole.is_empty()
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || (unsigned.contains('.') && fraction.is_empty())
        || !fraction.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(bad());
    }
    if fraction.bytes().skip(9).any(|digit| digit != b'0') {
        return Err(invalid(
            line,
            "decimal time",
            "precision finer than exact nanoseconds",
        ));
    }
    let mut scaled = whole
        .parse::<i128>()
        .map_err(|_| bad())?
        .checked_mul(1_000_000_000)
        .ok_or_else(bad)?;
    let mut fractional = 0_i128;
    for index in 0..9 {
        fractional = fractional * 10
            + i128::from(fraction.as_bytes().get(index).copied().unwrap_or(b'0') - b'0');
    }
    scaled = scaled.checked_add(fractional).ok_or_else(bad)?;
    if negative {
        scaled = scaled.checked_neg().ok_or_else(bad)?;
    }
    i64::try_from(scaled).map_err(|_| bad())
}

fn origin_utc(text: &str, line: usize) -> Result<UtcTimestamp, StpPhaseError> {
    let bad = || {
        invalid(
            line,
            "origin UTC",
            "unsupported calendar, leap second or instant range",
        )
    };
    let (date, time) = text.split_once(',').ok_or_else(bad)?;
    let date: Vec<_> = date.split('/').take(4).collect();
    let time: Vec<_> = time.split(':').take(4).collect();
    if date.len() != 3 || time.len() != 3 || date[0].len() != 4 {
        return Err(bad());
    }
    let component = |text: &str, maximum: usize| -> Result<u32, StpPhaseError> {
        if text.is_empty() || text.len() > maximum || !text.bytes().all(|b| b.is_ascii_digit()) {
            return Err(bad());
        }
        text.parse().map_err(|_| bad())
    };
    let year = i32::try_from(component(date[0], 4)?).map_err(|_| bad())?;
    let month = u8::try_from(component(date[1], 2)?).map_err(|_| bad())?;
    let month = Month::try_from(month).map_err(|_| bad())?;
    let day = u8::try_from(component(date[2], 2)?).map_err(|_| bad())?;
    let day = Date::from_calendar_date(year, month, day).map_err(|_| bad())?;
    let hour = u8::try_from(component(time[0], 2)?).map_err(|_| bad())?;
    let minute = u8::try_from(component(time[1], 2)?).map_err(|_| bad())?;
    let minute = Time::from_hms(hour, minute, 0).map_err(|_| bad())?;
    let calendar = PrimitiveDateTime::new(day, minute).assume_utc();
    let seconds_whole = time[2].split('.').next().ok_or_else(bad)?;
    component(seconds_whole, 2)?;
    let seconds = decimal_nanos(time[2], line)?;
    if !(0..60_000_000_000).contains(&seconds) {
        return Err(bad());
    }
    let nanos = calendar
        .unix_timestamp()
        .checked_mul(1_000_000_000)
        .and_then(|nanos| nanos.checked_add(seconds))
        .ok_or_else(bad)?;
    UtcTimestamp::from_unix_nanos(nanos).map_err(|_| bad())
}

/// Parse a complete original STP phase file without clocks, inference or I/O.
///
/// # Errors
/// Rejects the entire file on unsupported columns, invalid identity/geometry,
/// non-finite values, inexact timestamps or exceeded bounds. Original line
/// numbers include blank lines. Both legacy nine-column and current ten-column
/// event headers are supported; only location `--` is normalized to blank.
/// Source fields containing the canonical FDSN delimiter `_` are refused to
/// prevent two different source tuples from aliasing one channel identity.
pub fn parse_stp_phase(bytes: &[u8]) -> Result<StpPhaseFile, StpPhaseError> {
    if bytes.len() > MAX_STP_PHASE_BYTES {
        return Err(StpPhaseError::TooLarge {
            observed: bytes.len(),
            maximum: MAX_STP_PHASE_BYTES,
        });
    }
    if !bytes.is_ascii()
        || bytes
            .iter()
            .any(|b| b.is_ascii_control() && !matches!(b, b'\t' | b'\r' | b'\n'))
    {
        return Err(StpPhaseError::InvalidText);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| StpPhaseError::InvalidText)?;
    let mut lines = text
        .lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty());
    let (index, header) = lines.next().ok_or(StpPhaseError::Empty)?;
    let line_number = index + 1;
    let fields: Vec<_> = header
        .trim_start_matches('#')
        .split_ascii_whitespace()
        .take(11)
        .collect();
    if !matches!(fields.len(), 9 | 10) {
        return Err(StpPhaseError::ColumnCount { line: line_number });
    }
    if fields.iter().any(|field| field.len() > 64)
        || fields[0].is_empty()
        || fields[0].len() > 24
        || !fields[0].bytes().all(|b| b.is_ascii_digit())
    {
        return Err(invalid(
            line_number,
            "event identity/header",
            "invalid bounded header",
        ));
    }
    let origin_index = if fields.len() == 10 { 3 } else { 2 };
    let latitude = number(fields[origin_index + 1], line_number, "event latitude")?;
    let longitude = number(fields[origin_index + 2], line_number, "event longitude")?;
    if !(-90.0..=90.0).contains(&latitude) || !(-180.0..=180.0).contains(&longitude) {
        return Err(invalid(
            line_number,
            "event geometry",
            "coordinates outside geographic range",
        ));
    }
    number(fields[origin_index + 3], line_number, "event depth")?;
    number(fields[origin_index + 4], line_number, "event magnitude")?;
    let event = StpEventReference {
        event_id: fields[0].to_owned(),
        origin_text: fields[origin_index].to_owned(),
        origin_utc: origin_utc(fields[origin_index], line_number)?,
        fields: fields.iter().map(|field| (*field).to_owned()).collect(),
        raw_row: header.to_owned(),
        line_number,
    };
    let raw_sha256 = ContentHash::from_bytes(Sha256::digest(bytes).into());
    let mut observations = Vec::new();
    for (index, row) in lines {
        let line = index + 1;
        if observations.len() == MAX_STP_PHASE_OBSERVATIONS {
            return Err(StpPhaseError::TooManyObservations {
                maximum: MAX_STP_PHASE_OBSERVATIONS,
            });
        }
        let fields: Vec<_> = row.split_ascii_whitespace().take(14).collect();
        if fields.len() != 13 {
            return Err(StpPhaseError::ColumnCount { line });
        }
        if fields.iter().any(|field| field.len() > 64)
            || fields[..4].iter().any(|field| {
                field.is_empty()
                    || field.len() > 16
                    || !field
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
            || fields[2].len() != 3
        {
            return Err(invalid(
                line,
                "source identity",
                "unsupported exact source fields",
            ));
        }
        let latitude = number(fields[4], line, "latitude")?;
        let longitude = number(fields[5], line, "longitude")?;
        number(fields[6], line, "elevation")?;
        let quality = number(fields[10], line, "provider quality")?;
        number(fields[11], line, "epicentral distance")?;
        if !(-90.0..=90.0).contains(&latitude)
            || !(-180.0..=180.0).contains(&longitude)
            || !(0.0..=1.0).contains(&quality)
        {
            return Err(invalid(line, "geometry/quality", "outside declared range"));
        }
        let location = if fields[3] == "--" { "" } else { fields[3] };
        let channel = fields[2].as_bytes();
        let canonical = format!(
            "FDSN:{}_{}_{}_{}_{}_{}",
            fields[0],
            fields[1],
            location,
            char::from(channel[0]),
            char::from(channel[1]),
            char::from(channel[2])
        );
        let source = SourceIdentity::new(
            format!("{}.{}.{}.{}", fields[0], fields[1], fields[3], fields[2]),
            canonical,
        )
        .map_err(|_| invalid(line, "source identity", "unsupported source identifier"))?;
        let arrival = event
            .origin_utc
            .unix_nanos()
            .checked_add(decimal_nanos(fields[12], line)?)
            .ok_or_else(|| invalid(line, "arrival UTC", "timestamp overflow"))?;
        let arrival_utc = UtcTimestamp::from_unix_nanos(arrival)
            .map_err(|_| invalid(line, "arrival UTC", "outside supported instant range"))?;
        observations.push(StpPhaseObservation {
            reference_id: ContentHash::from_bytes(
                Sha256::digest(format!("{}:{line}", raw_sha256.to_hex()).as_bytes()).into(),
            ),
            source,
            network: fields[0].to_owned(),
            station: fields[1].to_owned(),
            channel: fields[2].to_owned(),
            location: location.to_owned(),
            raw_location: fields[3].to_owned(),
            detailed_phase: fields[7].to_owned(),
            polarity: fields[8].to_owned(),
            onset_code: fields[9].to_owned(),
            provider_quality: fields[10].to_owned(),
            latitude_text: fields[4].to_owned(),
            longitude_text: fields[5].to_owned(),
            elevation_text: fields[6].to_owned(),
            epicentral_distance_text: fields[11].to_owned(),
            offset_seconds: fields[12].to_owned(),
            arrival_utc,
            raw_row: row.to_owned(),
            line_number: line,
        });
    }
    Ok(StpPhaseFile {
        raw_sha256,
        event,
        observations,
    })
}
