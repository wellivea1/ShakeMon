use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, ensure};

use super::{
    CI_NETWORK_DOI, EVIDENCE_POPULATION, MANIFEST_SCHEMA, REQUEST_SCHEMA, SCEDC_BUCKET,
    SCEDC_DATASET_DOI, SCEDC_REGION, SCEDC_TERMS_ID, STORAGE_NAMESPACE,
    model::{
        AvailabilitySnapshot, Manifest, ObjectAvailability, ObjectKind, OrdinalDay, PlanRequest,
        PlannedObject, Projection, SourceTerms, SplitRole, StationSelection,
    },
};

pub(crate) fn build_manifest(mut request: PlanRequest) -> Result<Manifest> {
    ensure!(
        request.schema_version == REQUEST_SCHEMA,
        "unsupported request schema {:?}",
        request.schema_version
    );
    validate_plan_id(&request.plan_id)?;
    validate_calendar_date(&request.access_date)?;
    ensure!(
        !request.stations.is_empty(),
        "at least one station is required"
    );
    ensure!(!request.days.is_empty(), "at least one UTC day is required");

    request.stations.sort_by(|left, right| {
        left.station
            .cmp(&right.station)
            .then_with(|| left.location.cmp(&right.location))
    });
    let mut station_identities = BTreeSet::new();
    for station in &mut request.stations {
        validate_station(station)?;
        station.channels.sort();
        ensure!(
            station_identities.insert(station.station.clone()),
            "duplicate station selection {:?}; schema v1 permits one location/channel family per station",
            station.station
        );
    }

    let mut days = request
        .days
        .iter()
        .map(|value| OrdinalDay::parse(value))
        .collect::<Result<Vec<_>>>()?;
    days.sort_unstable();
    days.dedup();
    ensure!(
        days.len() == request.days.len(),
        "UTC day selections must be unique"
    );
    request.days = days.iter().map(|day| day.canonical()).collect();

    let availability = normalize_availability(request.availability.take())?;
    request.availability = availability.clone();
    let availability_by_key = availability
        .as_ref()
        .map(|snapshot| {
            snapshot
                .objects
                .iter()
                .map(|object| (object.key.as_str(), object))
                .collect::<BTreeMap<_, _>>()
        })
        .unwrap_or_default();

    let mut objects = Vec::new();
    for station in &request.stations {
        objects.push(planned_object(
            ObjectKind::StationXml,
            stationxml_key(&station.station),
            Some(station),
            None,
            None,
            &availability_by_key,
        ));
        for day in &days {
            for channel in &station.channels {
                objects.push(planned_object(
                    ObjectKind::ContinuousWaveform,
                    continuous_waveform_key(&station.station, &station.location, channel, *day),
                    Some(station),
                    Some(channel.as_str()),
                    Some(*day),
                    &availability_by_key,
                ));
            }
        }
    }
    for year in days.iter().map(|day| day.year).collect::<BTreeSet<_>>() {
        objects.push(planned_object(
            ObjectKind::YearCatalog,
            year_catalog_key(year),
            None,
            None,
            None,
            &availability_by_key,
        ));
    }
    objects.sort_by(|left, right| left.key.cmp(&right.key));

    let expected_keys = objects
        .iter()
        .map(|object| object.key.as_str())
        .collect::<BTreeSet<_>>();
    for key in availability_by_key.keys() {
        ensure!(
            expected_keys.contains(*key),
            "availability contains unplanned key {key:?}"
        );
    }

    let limits = request.stage.limits();
    let station_count = request.stations.len();
    let day_count_per_station = days.len();
    let station_days = checked_product(station_count, day_count_per_station, "station-days")?;
    let waveform_object_count = count_kind(&objects, ObjectKind::ContinuousWaveform);
    let stationxml_object_count = count_kind(&objects, ObjectKind::StationXml);
    let catalog_object_count = count_kind(&objects, ObjectKind::YearCatalog);
    let total_object_count = objects.len();
    let resolved_object_count = objects
        .iter()
        .filter(|object| object.size_bytes.is_some())
        .count();
    let unresolved_object_count = total_object_count
        .checked_sub(resolved_object_count)
        .context("resolved object count exceeded total")?;
    let resolved_transfer_bytes = objects.iter().try_fold(0_u64, |total, object| {
        total
            .checked_add(object.size_bytes.unwrap_or(0))
            .context("resolved transfer-byte total overflow")
    })?;

    ensure!(
        station_count <= limits.max_stations,
        "stage allows at most {} stations",
        limits.max_stations
    );
    ensure!(
        day_count_per_station <= limits.max_days_per_station,
        "stage allows at most {} distinct days per station",
        limits.max_days_per_station
    );
    ensure!(
        station_days <= limits.max_station_days,
        "stage station-day budget exceeded"
    );
    ensure!(
        waveform_object_count <= limits.max_waveform_objects,
        "stage waveform-object budget exceeded"
    );
    ensure!(
        total_object_count <= limits.max_total_objects,
        "stage total-object budget exceeded"
    );
    ensure!(
        resolved_transfer_bytes <= limits.max_transfer_bytes,
        "stage transfer-byte budget exceeded"
    );

    let transfer_ready = unresolved_object_count == 0;
    Ok(Manifest {
        schema_version: MANIFEST_SCHEMA.to_owned(),
        plan_id: request.plan_id.clone(),
        stage: request.stage,
        source_terms: SourceTerms {
            terms_id: SCEDC_TERMS_ID.to_owned(),
            license_label: "SCEDC AWS direct grant; not represented as CC BY 4.0".to_owned(),
            license_url: "https://registry.opendata.aws/southern-california-earthquakes/"
                .to_owned(),
            dataset_doi: SCEDC_DATASET_DOI.to_owned(),
            network_doi: CI_NETWORK_DOI.to_owned(),
            accessed_on: request.access_date.clone(),
            raw_payload_public_redistribution_authorized: false,
            derived_window_public_redistribution_authorized: false,
            trained_weight_public_redistribution_authorized: false,
            japan_artifact_mixing_authorized: false,
        },
        limits,
        projection: Projection {
            station_count,
            day_count_per_station,
            station_days,
            waveform_object_count,
            stationxml_object_count,
            catalog_object_count,
            total_object_count,
            resolved_object_count,
            unresolved_object_count,
            resolved_transfer_bytes,
            transfer_ready,
        },
        objects,
        request,
        // Sizes and ETags can only come from an S3 listing, so a manifest that
        // carries them is network-derived even though this planner opens no
        // socket itself. Reporting `false` here once a snapshot exists would
        // misdescribe how the byte budget was established.
        acquisition_mode: if availability.is_some() {
            "acquire_only_manifest_from_metadata_listings".to_owned()
        } else {
            "acquire_only_manifest_no_network".to_owned()
        },
        network_access_performed: availability.is_some(),
        raw_payloads_retained: false,
        warning_capability: false,
        qualification: if availability.is_some() {
            concat!(
                "bounded corpus planning with observed object existence and sizes; no payload ",
                "retrieved, and data integrity, DSP correctness, and scientific performance ",
                "remain unverified"
            )
            .to_owned()
        } else {
            concat!(
                "bounded corpus planning only; availability, data integrity, DSP correctness, ",
                "and scientific performance remain unverified"
            )
            .to_owned()
        },
    })
}

fn count_kind(objects: &[PlannedObject], kind: ObjectKind) -> usize {
    objects.iter().filter(|object| object.kind == kind).count()
}

fn normalize_availability(
    availability: Option<AvailabilitySnapshot>,
) -> Result<Option<AvailabilitySnapshot>> {
    let Some(mut availability) = availability else {
        return Ok(None);
    };
    validate_rfc3339_utc_seconds(&availability.observed_at_utc)?;
    ensure!(
        !availability.objects.is_empty(),
        "availability snapshot must contain at least one object"
    );
    availability
        .objects
        .sort_by(|left, right| left.key.cmp(&right.key));
    let mut keys = BTreeSet::new();
    for object in &availability.objects {
        ensure!(!object.key.is_empty(), "availability key must not be empty");
        ensure!(object.size_bytes > 0, "availability size must be positive");
        ensure!(
            keys.insert(object.key.clone()),
            "duplicate availability key {:?}",
            object.key
        );
        if let Some(etag) = &object.etag {
            ensure!(
                !etag.trim().is_empty() && etag.len() <= 256,
                "availability ETag must be non-empty and at most 256 bytes"
            );
        }
    }
    Ok(Some(availability))
}

fn planned_object(
    kind: ObjectKind,
    key: String,
    station: Option<&StationSelection>,
    channel: Option<&str>,
    day: Option<OrdinalDay>,
    availability_by_key: &BTreeMap<&str, &ObjectAvailability>,
) -> PlannedObject {
    let availability = availability_by_key.get(key.as_str()).copied();
    PlannedObject {
        kind,
        bucket: SCEDC_BUCKET.to_owned(),
        region: SCEDC_REGION.to_owned(),
        key,
        network: "CI".to_owned(),
        station: station.map(|selection| selection.station.to_owned()),
        location: station.map(|selection| selection.location.to_owned()),
        channel: channel.map(str::to_owned),
        utc_day: day.map(OrdinalDay::canonical),
        size_bytes: availability.map(|object| object.size_bytes),
        etag: availability
            .and_then(|object| object.etag.as_deref())
            .map(str::to_owned),
        content_sha256: None,
        source_terms_id: SCEDC_TERMS_ID.to_owned(),
        evidence_population: EVIDENCE_POPULATION.to_owned(),
        storage_namespace: STORAGE_NAMESPACE.to_owned(),
    }
}

fn validate_station(station: &StationSelection) -> Result<()> {
    validate_seed_code(&station.station, 1, 5, "station")?;
    ensure!(
        station.location.is_empty()
            || (station.location.len() == 2 && station.location.bytes().all(is_seed_code_byte)),
        "location must be empty or exactly two uppercase ASCII letters/digits"
    );
    ensure!(
        station.channels.len() == 3,
        "each station must select exactly three channels"
    );
    ensure!(
        !station.rationale.trim().is_empty() && station.rationale.len() <= 512,
        "station rationale must be 1..=512 bytes"
    );
    ensure!(
        station.split_role == SplitRole::Development,
        "only development split is permitted before protected freeze"
    );

    let mut channels = BTreeSet::new();
    let mut prefixes = BTreeSet::new();
    let mut suffixes = BTreeSet::new();
    for channel in &station.channels {
        validate_seed_code(channel, 3, 3, "channel")?;
        ensure!(
            channels.insert(channel.clone()),
            "channel selections must be unique"
        );
        prefixes.insert(channel[..2].to_owned());
        suffixes.insert(channel.as_bytes()[2]);
    }
    ensure!(
        prefixes.len() == 1,
        "three-component channels must share one two-character family"
    );
    ensure!(
        suffixes == BTreeSet::from(*b"ENZ"),
        "initial manifest supports exact E/N/Z channel triads only"
    );
    Ok(())
}

fn validate_plan_id(value: &str) -> Result<()> {
    ensure!(
        (1..=96).contains(&value.len()),
        "plan_id must be 1..=96 bytes"
    );
    ensure!(
        value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_')
        }),
        "plan_id may contain only lowercase ASCII letters, digits, hyphen, and underscore"
    );
    Ok(())
}

fn validate_seed_code(value: &str, minimum: usize, maximum: usize, label: &str) -> Result<()> {
    ensure!(
        (minimum..=maximum).contains(&value.len()),
        "{label} length must be {minimum}..={maximum}"
    );
    ensure!(
        value.bytes().all(is_seed_code_byte),
        "{label} must contain only uppercase ASCII letters/digits"
    );
    Ok(())
}

const fn is_seed_code_byte(byte: u8) -> bool {
    byte.is_ascii_uppercase() || byte.is_ascii_digit()
}

pub(crate) fn continuous_waveform_key(
    station: &str,
    location: &str,
    channel: &str,
    day: OrdinalDay,
) -> String {
    let station = pad_seed_field(station, 5);
    let location = if location.is_empty() {
        "__".to_owned()
    } else {
        location.to_owned()
    };
    let filename = format!(
        "CI{station}{channel}{location}_{:04}{:03}.ms",
        day.year, day.ordinal
    );
    format!(
        "continuous_waveforms/{:04}/{:04}_{:03}/{filename}",
        day.year, day.year, day.ordinal
    )
}

/// The narrowest S3 prefix that still covers every continuous object this
/// project plans for one station on one UTC day.
///
/// The network code leads the object name, so carrying `CI` in the prefix is
/// what keeps a day listing from returning another operator's data; the archive
/// holds `AZ` under the same day directory and sorts it ahead of `CI`.
pub(crate) fn continuous_station_day_prefix(station: &str, day: OrdinalDay) -> String {
    format!(
        "continuous_waveforms/{:04}/{:04}_{:03}/CI{}",
        day.year,
        day.year,
        day.ordinal,
        pad_seed_field(station, 5)
    )
}

pub(crate) fn stationxml_key(station: &str) -> String {
    format!("FDSNstationXML/CI/CI_{station}.xml")
}

pub(crate) fn year_catalog_key(year: i32) -> String {
    format!("earthquake_catalogs/SCEC_DC/{year:04}.catalog")
}

fn pad_seed_field(value: &str, width: usize) -> String {
    let mut output = String::with_capacity(width);
    output.push_str(value);
    output.extend(std::iter::repeat_n('_', width.saturating_sub(value.len())));
    output
}

fn checked_product(left: usize, right: usize, label: &str) -> Result<u64> {
    let value = left
        .checked_mul(right)
        .with_context(|| format!("{label} overflow"))?;
    u64::try_from(value).with_context(|| format!("{label} does not fit u64"))
}

impl OrdinalDay {
    pub(crate) fn parse(value: &str) -> Result<Self> {
        let (year, ordinal) = value
            .split_once('-')
            .with_context(|| format!("UTC day {value:?} must use YYYY-DDD"))?;
        ensure!(
            year.len() == 4,
            "UTC day {value:?} year must have four digits"
        );
        ensure!(
            ordinal.len() == 3,
            "UTC day {value:?} ordinal must have three digits"
        );
        ensure!(
            year.bytes().all(|byte| byte.is_ascii_digit())
                && ordinal.bytes().all(|byte| byte.is_ascii_digit()),
            "UTC day {value:?} must contain only digits and one hyphen"
        );
        let year = year
            .parse::<i32>()
            .with_context(|| format!("parse year from UTC day {value:?}"))?;
        let ordinal = ordinal
            .parse::<u16>()
            .with_context(|| format!("parse ordinal from UTC day {value:?}"))?;
        ensure!(
            (1999..=9999).contains(&year),
            "UTC day year must be 1999..=9999"
        );
        let maximum = if is_leap_year(year) { 366 } else { 365 };
        ensure!(
            (1..=maximum).contains(&ordinal),
            "UTC day {value:?} ordinal exceeds the year"
        );
        Ok(Self { year, ordinal })
    }

    pub(crate) fn canonical(self) -> String {
        format!("{:04}-{:03}", self.year, self.ordinal)
    }
}

fn validate_calendar_date(value: &str) -> Result<()> {
    let mut parts = value.split('-');
    let year = parts.next().context("access_date missing year")?;
    let month = parts.next().context("access_date missing month")?;
    let day = parts.next().context("access_date missing day")?;
    ensure!(parts.next().is_none(), "access_date must use YYYY-MM-DD");
    ensure!(
        year.len() == 4 && month.len() == 2 && day.len() == 2,
        "access_date must use YYYY-MM-DD"
    );
    ensure!(
        year.bytes().all(|byte| byte.is_ascii_digit())
            && month.bytes().all(|byte| byte.is_ascii_digit())
            && day.bytes().all(|byte| byte.is_ascii_digit()),
        "access_date must contain only digits and hyphens"
    );
    let year = year.parse::<i32>()?;
    let month = month.parse::<u8>()?;
    let day = day.parse::<u8>()?;
    ensure!(
        (1999..=9999).contains(&year),
        "access_date year must be 1999..=9999"
    );
    ensure!(
        (1..=12).contains(&month),
        "access_date month must be 01..=12"
    );
    ensure!(
        (1..=days_in_month(year, month)).contains(&day),
        "access_date day exceeds the month"
    );
    Ok(())
}

fn validate_rfc3339_utc_seconds(value: &str) -> Result<()> {
    ensure!(value.is_ascii(), "observed_at_utc must contain ASCII only");
    ensure!(
        value.len() == 20,
        "observed_at_utc must use YYYY-MM-DDTHH:MM:SSZ"
    );
    let bytes = value.as_bytes();
    ensure!(
        bytes[4] == b'-'
            && bytes[7] == b'-'
            && bytes[10] == b'T'
            && bytes[13] == b':'
            && bytes[16] == b':'
            && bytes[19] == b'Z',
        "observed_at_utc must use YYYY-MM-DDTHH:MM:SSZ"
    );
    validate_calendar_date(&value[..10])?;
    let hour = value[11..13].parse::<u8>()?;
    let minute = value[14..16].parse::<u8>()?;
    let second = value[17..19].parse::<u8>()?;
    ensure!(
        hour <= 23 && minute <= 59 && second <= 59,
        "observed_at_utc time is outside UTC clock bounds"
    );
    Ok(())
}

const fn is_leap_year(year: i32) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

const fn days_in_month(year: i32, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}
