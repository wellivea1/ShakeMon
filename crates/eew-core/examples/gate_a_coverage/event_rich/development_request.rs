//! Shared bounded declaration check for two ordinary development exporters.
use super::{EventRichConfiguration, read_bounded_file, sha256_hex};
use serde_json::Value;
use std::{collections::BTreeSet, error::Error, path::Path};

pub(super) fn verify(
    path: &Path,
    expected_sha256: &str,
    configuration: &EventRichConfiguration,
) -> Result<(), Box<dyn Error>> {
    let request_bytes = read_bounded_file(path, 1_048_576, "development request")?;
    if sha256_hex(&request_bytes) != expected_sha256 {
        return Err("development request hash disagrees".into());
    }
    let request: Value = serde_json::from_slice(&request_bytes)?;
    if request["schema_version"] != "eew.scedc-corpus-plan.request/1"
        || request["stage"] != "gate_a_development"
        || request["plan_id"] != configuration.corpus.plan_id
    {
        return Err("a matching Gate A development request is required".into());
    }
    let stations = request["stations"]
        .as_array()
        .ok_or("development stations absent")?;
    let mut declared = BTreeSet::new();
    for station in stations {
        if station["split_role"] != "development" {
            return Err("protected or unknown split roles cannot enter development".into());
        }
        if !declared.insert(
            station["station"]
                .as_str()
                .ok_or("development station absent")?,
        ) {
            return Err("development request repeats a station".into());
        }
    }
    if declared
        != configuration
            .stations
            .iter()
            .map(|item| item.station_id.as_str())
            .collect()
    {
        return Err("configured stations disagree with the development request".into());
    }
    let days = request["days"]
        .as_array()
        .ok_or("development days absent")?
        .iter()
        .map(development_day)
        .collect::<Result<Vec<_>, _>>()?;
    for interval in &configuration.intervals {
        if !days.iter().any(|&(start, end)| {
            interval.start_unix_nanos >= start && interval.end_exclusive_unix_nanos <= end
        }) {
            return Err("configured interval is outside the declared development days".into());
        }
    }
    for station in &configuration.stations {
        let declared = stations
            .iter()
            .find(|item| item["station"] == station.station_id)
            .ok_or("development station absent")?;
        let location = declared["location"]
            .as_str()
            .ok_or("development location absent")?;
        let location = if location.is_empty() { "--" } else { location };
        let channels = declared["channels"]
            .as_array()
            .ok_or("development channels absent")?;
        for stream in &station.streams {
            let parts = stream.fdsn.split('.').collect::<Vec<_>>();
            if parts.len() != 4
                || parts[2] != location
                || !channels
                    .iter()
                    .any(|channel| channel.as_str() == Some(parts[3]))
            {
                return Err(
                    "configured source is outside the declared development channels".into(),
                );
            }
        }
    }
    Ok(())
}

fn development_day(value: &Value) -> Result<(i64, i64), Box<dyn Error>> {
    let text = value.as_str().ok_or("development day is not a string")?;
    let (year, ordinal) = text
        .split_once('-')
        .ok_or("development day must be YYYY-DDD")?;
    if year.len() != 4 || ordinal.len() != 3 {
        return Err("development day must be YYYY-DDD".into());
    }
    let year = year.parse::<i64>()?;
    let ordinal = ordinal.parse::<i64>()?;
    let year_days = |year: i64| {
        if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) {
            366
        } else {
            365
        }
    };
    if !(1970..2100).contains(&year) || !(1..=year_days(year)).contains(&ordinal) {
        return Err("development day is outside the supported calendar".into());
    }
    let prior_days = (1970..year).map(year_days).sum::<i64>() + ordinal - 1;
    let day_nanos = 86_400_000_000_000_i64;
    Ok((prior_days * day_nanos, (prior_days + 1) * day_nanos))
}
