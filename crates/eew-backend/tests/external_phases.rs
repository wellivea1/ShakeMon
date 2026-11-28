//! External reference/session admission, through the real verified archive path.
use std::{error::Error, fs};

use eew_backend::{
    ExternalReference, FileReference, HISTORICAL_SESSION_SCHEMA, HISTORICAL_SESSION_SCHEMA_V1,
    HISTORICAL_SESSION_SCHEMA_V3, HistoricalSession, ReferenceKind,
    external_phase::ExternalPhaseSupport,
    historical::{SessionError, verify, verify_file_path},
    read_session,
};
use miniseed_rs::{EncodingFormat, MseedRecord, NanoTime, Samples, encode};
use sha2::{Digest, Sha256};

const START: i64 = 946_684_800_000_000_000;
const HEADER: &str = "700001 eq l 2000/01/01,00:00:00.003 34.0 -118.0 10.0 1.2 l 1.0";
const ROW: &str = "CI AAA HHZ 00 30.0 -110.0 999.0 P c. i 0.8 3.0 0.072";
const SOURCE: &str = "FDSN:CI_AAA_00_H_H_Z";

fn metadata(start: &str, end: &str) -> String {
    format!(
        r#"<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.2">
<Source>authored-external-phase-test</Source><Created>2000-01-01T00:00:00Z</Created>
<Network code="CI" startDate="1999-01-01T00:00:00Z"><Station code="AAA" startDate="1999-01-01T00:00:00Z">
<Latitude>34</Latitude><Longitude>-118</Longitude><Elevation>100</Elevation><Site><Name>Authored</Name></Site>
<Channel code="HHZ" locationCode="00" startDate="{start}" {end}>
<Latitude>34</Latitude><Longitude>-118</Longitude><Elevation>100</Elevation><Depth>1</Depth>
<Azimuth>0</Azimuth><Dip>-90</Dip><SampleRate>100</SampleRate>
<Response><InstrumentSensitivity><Value>2000</Value><Frequency>10</Frequency>
<InputUnits><Name>M/S</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits>
</InstrumentSensitivity></Response></Channel></Station></Network></FDSNStationXML>"#
    )
}

fn session(
    xml: &str,
    phases: &str,
) -> Result<(tempfile::TempDir, HistoricalSession), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let waveform = encode(
        &MseedRecord::new_v3()
            .with_nslc("CI", "AAA", "00", "HHZ")
            .with_start_time(NanoTime {
                year: 2000,
                day: 1,
                hour: 0,
                minute: 0,
                second: 0,
                nanosecond: 0,
            })
            .with_sample_rate(100.0)
            .with_encoding(EncodingFormat::Int32)
            .with_samples(Samples::Int(vec![1; 100])),
    )?;
    let mut files = Vec::new();
    for (name, kind, bytes) in [
        (
            "waveform.ms",
            ReferenceKind::WaveformObject,
            waveform.as_slice(),
        ),
        (
            "station.xml",
            ReferenceKind::StationMetadata,
            xml.as_bytes(),
        ),
        (
            "event.phase",
            ReferenceKind::ExternalStpPhases,
            phases.as_bytes(),
        ),
    ] {
        let path = directory.path().join(name);
        fs::write(&path, bytes)?;
        files.push(FileReference {
            metadata_source_url: None,
            kind,
            path,
            sha256: format!("{:x}", Sha256::digest(bytes)),
            canonical_source: (kind == ReferenceKind::WaveformObject).then(|| SOURCE.to_owned()),
        });
    }
    Ok((
        directory,
        HistoricalSession {
            metadata_parser_identity: None,
            station_motion_development: None,
            system_source_development: None,
            station_processing: None,
            source_development: None,
            schema_version: HISTORICAL_SESSION_SCHEMA_V3.to_owned(),
            session_id: "authored-external-phase".to_owned(),
            evidence_class: "synthetic_fault_injection".to_owned(),
            provider: "authored-provider".to_owned(),
            endpoint: "authored-endpoint".to_owned(),
            start_unix_nanos: START,
            end_exclusive_unix_nanos: START + 1_000_000_000,
            channels: vec![SOURCE.to_owned()],
            files,
            expected_stream_registry: None,
            external_reference: Some(ExternalReference {
                authority: "authored-catalog".to_owned(),
                event_id: "700001".to_owned(),
                origin_unix_nanos: START,
                latitude_degrees: 34.0,
                longitude_degrees: -118.0,
                depth_km: 10.0,
                magnitude: None,
                magnitude_scale: None,
            }),
            metadata_source_url: Some("https://example.invalid/authored-stationxml".to_owned()),
        },
    ))
}

#[test]
fn per_file_stationxml_urls_keep_distinct_provenance_and_legacy_fallback()
-> Result<(), Box<dyn Error>> {
    let (directory, mut descriptor) = session(
        &metadata("1999-01-01T00:00:00Z", ""),
        &format!("{HEADER}\n{ROW}"),
    )?;
    descriptor.schema_version = eew_backend::HISTORICAL_SESSION_SCHEMA_V6.to_owned();
    let second = metadata("1999-01-01T00:00:00Z", "").replace("AAA", "BBB");
    let path = directory.path().join("second.xml");
    fs::write(&path, &second)?;
    descriptor.files.push(FileReference {
        metadata_source_url: Some("https://example.invalid/BBB.xml".to_owned()),
        kind: ReferenceKind::StationMetadata,
        path,
        sha256: format!("{:x}", Sha256::digest(second.as_bytes())),
        canonical_source: None,
    });
    let admitted =
        eew_backend::detection::admit_session_metadata(&mut verify(descriptor.clone())?)?;
    assert!(admitted.refusals.is_empty());
    assert_eq!(admitted.snapshots.len(), 2);
    assert_eq!(
        admitted.snapshots[0].provenance().source_url(),
        "https://example.invalid/authored-stationxml"
    );
    assert_eq!(
        admitted.snapshots[1].provenance().source_url(),
        "https://example.invalid/BBB.xml"
    );
    descriptor.metadata_source_url = None;
    descriptor.files[1].metadata_source_url = Some("https://example.invalid/AAA.xml".to_owned());
    let admitted =
        eew_backend::detection::admit_session_metadata(&mut verify(descriptor.clone())?)?;
    assert!(admitted.refusals.is_empty());
    assert_eq!(
        admitted.snapshots[0].provenance().source_url(),
        "https://example.invalid/AAA.xml"
    );
    assert_eq!(
        admitted.snapshots[1].provenance().source_url(),
        "https://example.invalid/BBB.xml"
    );
    descriptor.files[1].metadata_source_url = None;
    let admitted =
        eew_backend::detection::admit_session_metadata(&mut verify(descriptor.clone())?)?;
    assert_eq!(admitted.snapshots.len(), 1);
    assert_eq!(admitted.refusals.len(), 1);
    assert_eq!(
        admitted.snapshots[0].provenance().source_url(),
        "https://example.invalid/BBB.xml"
    );
    descriptor.files[1].metadata_source_url = Some(String::new());
    descriptor.metadata_source_url = Some("https://example.invalid/fallback.xml".to_owned());
    let admitted = eew_backend::detection::admit_session_metadata(&mut verify(descriptor)?)?;
    assert_eq!(admitted.snapshots.len(), 1);
    assert_eq!(admitted.refusals.len(), 1);
    assert_eq!(
        admitted.snapshots[0].provenance().source_url(),
        "https://example.invalid/BBB.xml"
    );
    Ok(())
}

#[test]
fn per_file_metadata_url_requires_schema_six_and_metadata_kind() -> Result<(), Box<dyn Error>> {
    let (_directory, mut descriptor) = session(
        &metadata("1999-01-01T00:00:00Z", ""),
        &format!("{HEADER}\n{ROW}"),
    )?;
    descriptor.files[1].metadata_source_url = Some("https://example.invalid/AAA.xml".to_owned());
    assert!(matches!(
        verify(descriptor.clone()),
        Err(SessionError::InvalidFileMetadataSourceUrl { index: 1 })
    ));
    descriptor.schema_version = eew_backend::HISTORICAL_SESSION_SCHEMA_V6.to_owned();
    descriptor.files[0].metadata_source_url = descriptor.files[1].metadata_source_url.take();
    assert!(matches!(
        verify(descriptor),
        Err(SessionError::InvalidFileMetadataSourceUrl { index: 0 })
    ));
    Ok(())
}

#[test]
fn schema_six_selects_earthscope_admission_before_normalizing_verified_waveforms()
-> Result<(), Box<dyn Error>> {
    let xml = metadata("1999-01-01T00:00:00", "")
        .replace(
            r#"schemaVersion="1.2""#,
            r#"schemaVersion="1.2" xmlns:iris="http://www.fdsn.org/xml/station/1/iris""#,
        )
        .replace(
            r#"<Station code="AAA""#,
            r#"<Station code="AAA" iris:alternateNetworkCodes="_FDSN,IU""#,
        );
    let (_directory, mut descriptor) = session(&xml, &format!("{HEADER}\n{ROW}"))?;
    let legacy = read_session(&mut verify(descriptor.clone())?)?;
    assert_eq!(legacy.metadata_refusals().len(), 1);
    assert!(legacy.normalized().is_empty());

    let profile = eew_ingest::StationXmlAdmissionProfile::ProviderV5;
    descriptor.metadata_parser_identity = Some(profile.parser_identity().to_owned());
    assert!(matches!(
        verify(descriptor.clone()),
        Err(SessionError::InvalidMetadataParserIdentity)
    ));
    descriptor.schema_version = eew_backend::HISTORICAL_SESSION_SCHEMA_V6.to_owned();
    let selected = read_session(&mut verify(descriptor.clone())?)?;
    assert!(selected.metadata_refusals().is_empty());
    let [record] = selected.normalized() else {
        return Err("expected one normalized original waveform record".into());
    };
    assert_eq!(record.summary().canonical_source, SOURCE);
    assert_eq!(
        record.summary().metadata_parser_identity,
        profile.parser_identity()
    );

    descriptor.metadata_parser_identity = Some("unregistered".to_owned());
    assert!(matches!(
        verify(descriptor),
        Err(SessionError::InvalidMetadataParserIdentity)
    ));
    Ok(())
}

#[test]
fn pinned_phases_resolve_exact_epochs_without_rebasing_or_rereading() -> Result<(), Box<dyn Error>>
{
    let (directory, descriptor) = session(
        &metadata("1999-01-01T00:00:00Z", ""),
        &format!("{HEADER}\n{ROW}\n{ROW}"),
    )?;
    let manifest = directory.path().join("session.json");
    let mut relative = descriptor.clone();
    for file in &mut relative.files {
        file.path = file.path.file_name().ok_or("no filename")?.into();
    }
    fs::write(&manifest, serde_json::to_vec(&relative)?)?;
    let mut verified = verify_file_path(&manifest)?;
    let phase_file = verified
        .files()
        .iter()
        .find(|file| file.reference.kind == ReferenceKind::ExternalStpPhases)
        .ok_or("missing phases")?;
    let original_hash = phase_file.reference.sha256.clone();
    assert_eq!(
        phase_file
            .external_phases()
            .ok_or("no parsed phases")?
            .observations
            .len(),
        2
    );
    // Verify once, consume the retained bytes even if the caller's path changes.
    fs::write(&descriptor.files[2].path, b"changed after verification")?;
    let archive = read_session(&mut verified)?;
    assert_eq!(archive.records_read(), 1);
    assert_eq!(archive.external_phases().len(), 2);
    let input = &archive.external_phases()[0];
    assert_eq!(input.raw_file_sha256.to_hex(), original_hash);
    assert_eq!(
        input.observation.arrival_utc.unix_nanos(),
        START + 75_000_000
    );
    assert_eq!(input.event.origin_utc.unix_nanos(), START + 3_000_000);
    let difference = input
        .catalog_difference
        .as_ref()
        .ok_or("origin disagreement lost")?;
    assert!(difference.event_id_matches);
    assert_eq!(difference.catalog_origin_unix_nanos, START);
    let ExternalPhaseSupport::Ready {
        station_position,
        metadata_epoch_sha256,
        metadata_snapshot_sha256,
        elevation_meters,
        ..
    } = &input.support
    else {
        return Err(format!("expected admitted metadata: {:?}", input.support).into());
    };
    assert_eq!(station_position.latitude_deg(), 34.0);
    assert_eq!(station_position.longitude_deg(), -118.0);
    assert_eq!(*elevation_meters, 100.0);
    assert_ne!(metadata_epoch_sha256, metadata_snapshot_sha256);
    assert_eq!(input.observation.latitude_text, "30.0");
    assert_ne!(
        input.observation.reference_id,
        archive.external_phases()[1].observation.reference_id
    );
    assert!(std::sync::Arc::ptr_eq(
        &input.event,
        &archive.external_phases()[1].event
    ));
    Ok(())
}

#[test]
fn epoch_half_open_boundaries_and_missing_provenance_refuse_science() -> Result<(), Box<dyn Error>>
{
    for (start, end, expected) in [
        ("2000-01-01T00:00:00.075Z", "", true),
        ("2000-01-01T00:00:00.075000001Z", "", false),
        (
            "1999-01-01T00:00:00Z",
            "endDate=\"2000-01-01T00:00:00.075Z\"",
            false,
        ),
    ] {
        let (_directory, descriptor) = session(&metadata(start, end), &format!("{HEADER}\n{ROW}"))?;
        let archive = read_session(&mut verify(descriptor)?)?;
        assert_eq!(
            matches!(
                archive.external_phases()[0].support,
                ExternalPhaseSupport::Ready { .. }
            ),
            expected
        );
        if !expected {
            assert_eq!(
                archive.external_phases()[0].support,
                ExternalPhaseSupport::MissingMetadataEpoch
            );
        }
    }
    let (_directory, mut descriptor) = session(
        &metadata("1999-01-01T00:00:00Z", ""),
        &format!("{HEADER}\n{ROW}"),
    )?;
    descriptor.metadata_source_url = None;
    let archive = read_session(&mut verify(descriptor)?)?;
    assert_eq!(
        archive.external_phases()[0].support,
        ExternalPhaseSupport::MissingMetadataEpoch
    );
    Ok(())
}

#[test]
fn duplicate_metadata_outside_span_and_missing_sources_remain_explicit()
-> Result<(), Box<dyn Error>> {
    let rows = format!(
        "{HEADER}\n{ROW}\n{}\n{}",
        ROW.replace("0.072", "1.0"),
        ROW.replace("AAA", "BBB")
    );
    let (directory, mut descriptor) = session(&metadata("1999-01-01T00:00:00Z", ""), &rows)?;
    let mut duplicate = descriptor.files[1].clone();
    duplicate.path = directory.path().join("second-station.xml");
    fs::copy(&descriptor.files[1].path, &duplicate.path)?;
    descriptor.files.push(duplicate);
    let archive = read_session(&mut verify(descriptor)?)?;
    assert_eq!(
        archive.external_phases()[0].support,
        ExternalPhaseSupport::AmbiguousMetadataEpoch
    );
    assert_eq!(
        archive.external_phases()[1].support,
        ExternalPhaseSupport::OutsideSession
    );
    assert_eq!(
        archive.external_phases()[2].support,
        ExternalPhaseSupport::MissingMetadataEpoch
    );
    Ok(())
}

#[test]
fn external_phase_sources_with_metadata_need_no_waveform_object() -> Result<(), Box<dyn Error>> {
    let rows = format!("{HEADER}\n{}", ROW.replace("AAA", "BBB"));
    let (directory, mut descriptor) = session(&metadata("1999-01-01T00:00:00Z", ""), &rows)?;
    let bytes = metadata("1999-01-01T00:00:00Z", "").replace("code=\"AAA\"", "code=\"BBB\"");
    let path = directory.path().join("external-station.xml");
    fs::write(&path, bytes.as_bytes())?;
    descriptor.files.push(FileReference {
        metadata_source_url: None,
        kind: ReferenceKind::StationMetadata,
        path,
        sha256: format!("{:x}", Sha256::digest(bytes.as_bytes())),
        canonical_source: None,
    });
    let archive = read_session(&mut verify(descriptor)?)?;
    assert!(matches!(
        archive.external_phases()[0].support,
        ExternalPhaseSupport::Ready { .. }
    ));
    assert!(archive.runs_for("FDSN:CI_BBB_00_H_H_Z").is_empty());
    Ok(())
}

#[test]
fn legacy_sessions_and_phase_schema_digest_format_and_file_bounds() -> Result<(), Box<dyn Error>> {
    let (directory, descriptor) = session(
        &metadata("1999-01-01T00:00:00Z", ""),
        &format!("{HEADER}\n{ROW}"),
    )?;
    for schema in [HISTORICAL_SESSION_SCHEMA_V1, HISTORICAL_SESSION_SCHEMA] {
        let mut legacy = descriptor.clone();
        legacy.schema_version = schema.to_owned();
        assert!(matches!(
            verify(legacy.clone()),
            Err(SessionError::ExternalPhasesRequireSchema3)
        ));
        legacy
            .files
            .retain(|file| file.kind != ReferenceKind::ExternalStpPhases);
        assert!(verify(legacy).is_ok());
    }
    let mut invalid = descriptor.clone();
    invalid.files[2].canonical_source = Some(SOURCE.to_owned());
    assert!(matches!(
        verify(invalid),
        Err(SessionError::UnexpectedFileSource { .. })
    ));
    fs::write(&descriptor.files[2].path, b"not an STP file")?;
    assert!(matches!(
        verify(descriptor.clone()),
        Err(SessionError::ContentChanged { .. })
    ));
    let mut changed = descriptor.clone();
    changed.files[2].sha256 = format!("{:x}", Sha256::digest(b"not an STP file"));
    assert!(matches!(
        verify(changed),
        Err(SessionError::InvalidExternalPhases { .. })
    ));
    let large = fs::File::create(directory.path().join("large.phase"))?;
    large.set_len(u64::try_from(eew_ingest::stp_phase::MAX_STP_PHASE_BYTES)? + 1)?;
    let mut overbound = descriptor;
    overbound.files[2].path = directory.path().join("large.phase");
    assert!(matches!(
        verify(overbound),
        Err(SessionError::FileTooLarge {
            maximum: 262_144,
            ..
        })
    ));
    Ok(())
}

#[test]
fn total_phase_observations_are_bounded_across_files() -> Result<(), Box<dyn Error>> {
    let rows = format!("{HEADER}\n{}", format!("{ROW}\n").repeat(3_100));
    let (directory, mut descriptor) = session(&metadata("1999-01-01T00:00:00Z", ""), &rows)?;
    for index in 0..3 {
        let mut reference = descriptor.files[2].clone();
        reference.path = directory.path().join(format!("extra-{index}.phase"));
        fs::copy(&descriptor.files[2].path, &reference.path)?;
        descriptor.files.push(reference);
    }
    assert!(matches!(
        verify(descriptor),
        Err(SessionError::TooManyExternalPhases {
            observed: 12_400,
            maximum: 10_000,
        })
    ));
    Ok(())
}
