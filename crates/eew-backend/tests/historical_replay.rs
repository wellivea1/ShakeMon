//! Opening a synthetic archive session and drawing from it.
//!
//! The fixture is synthesised here rather than checked in: structurally valid
//! miniSEED records encoded at test time, written to a scratch directory, and
//! referenced by a session descriptor with their true digests. It is component
//! evidence, not a historical waveform or H1 acceptance result. No provider
//! bytes enter the repository, and the path a user takes — verify, open, ask
//! for a viewport — is the path these tests exercise.

use std::{error::Error, fs, path::PathBuf};

use eew_backend::{
    BackendService, ExternalReference, FileReference, HISTORICAL_SESSION_SCHEMA, HistoricalSession,
    ReferenceKind,
};
use eew_protocol::{
    BuildIdentity, COMMAND_SCHEMA, Command, CommandArguments, CommandStatus, CommandType, Limits,
    OpaqueId, PROTOCOL_VERSION, ProducerIdentity, ProductKind, ProtocolTimestamp, Sha256Hex,
    WaveformRepresentation, WaveformViewportRequest,
};
use miniseed_rs::{EncodingFormat, MseedRecord, NanoTime, Samples, encode};
use sha2::{Digest, Sha256};

/// 2017-01-10T00:00:00Z, the instant the private corpus starts at.
const ORIGIN_NANOS: i64 = 1_484_006_400_000_000_000;

struct Scratch {
    directory: PathBuf,
}

impl Scratch {
    fn new(name: &str) -> Result<Self, Box<dyn Error>> {
        let directory = std::env::temp_dir().join(format!("eew-replay-{name}"));
        drop(fs::remove_dir_all(&directory));
        fs::create_dir_all(&directory)?;
        Ok(Self { directory })
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.directory));
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Encodes several consecutive miniSEED records for one channel.
fn channel_object(channel: &str, records: u8) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut object = Vec::new();
    for index in 0..records {
        // One second per record at 100 Hz, consecutive.
        let samples: Vec<i32> = (0..100)
            .map(|sample| i32::from(index) * 1000 + sample)
            .collect();
        let record = MseedRecord::new_v3()
            .with_nslc("XF", "TEST", "00", channel)
            .with_start_time(NanoTime {
                year: 2017,
                day: 10,
                hour: 0,
                minute: 0,
                second: index,
                nanosecond: 0,
            })
            .with_sample_rate(100.0)
            .with_encoding(EncodingFormat::Int32)
            .with_samples(Samples::Int(samples));
        object.extend_from_slice(&encode(&record)?);
    }
    Ok(object)
}

fn write_session(scratch: &Scratch) -> Result<PathBuf, Box<dyn Error>> {
    write_session_with(scratch, None)
}

fn write_session_with(
    scratch: &Scratch,
    external_reference: Option<ExternalReference>,
) -> Result<PathBuf, Box<dyn Error>> {
    let mut files = Vec::new();
    let mut channels = Vec::new();
    for channel in ["HHZ", "HHN", "HHE"] {
        let bytes = channel_object(channel, 6)?;
        let path = scratch.directory.join(format!("{channel}.ms"));
        fs::write(&path, &bytes)?;
        let source = format!("FDSN:XF_TEST_00_H_H_{}", &channel[2..]);
        channels.push(source.clone());
        files.push(FileReference {
            metadata_source_url: None,
            kind: ReferenceKind::WaveformObject,
            path,
            sha256: hex(&Sha256::digest(&bytes)),
            canonical_source: Some(source),
        });
    }
    let metadata = b"<FDSNStationXML xmlns=\"http://www.fdsn.org/xml/station/1\"/>";
    let metadata_path = scratch.directory.join("station.xml");
    fs::write(&metadata_path, metadata)?;
    files.push(FileReference {
        metadata_source_url: None,
        kind: ReferenceKind::StationMetadata,
        path: metadata_path,
        sha256: hex(&Sha256::digest(metadata)),
        canonical_source: None,
    });

    let descriptor = HistoricalSession {
        metadata_parser_identity: None,
        station_motion_development: None,
        system_source_development: None,
        station_processing: None,
        source_development: None,
        schema_version: HISTORICAL_SESSION_SCHEMA.to_owned(),
        session_id: "session.test.replay".to_owned(),
        evidence_class: "synthetic_fault_injection".to_owned(),
        provider: "test-provider".to_owned(),
        endpoint: "test-endpoint".to_owned(),
        metadata_source_url: Some("https://example.invalid/test/stationxml".to_owned()),
        start_unix_nanos: ORIGIN_NANOS,
        end_exclusive_unix_nanos: ORIGIN_NANOS + 6_000_000_000,
        channels,
        files,
        expected_stream_registry: None,
        external_reference,
    };
    let path = scratch.directory.join("session.json");
    fs::write(&path, serde_json::to_vec_pretty(&descriptor)?)?;
    Ok(path)
}

fn id(value: &str) -> Result<OpaqueId, Box<dyn Error>> {
    Ok(OpaqueId::new("test", value)?)
}

const fn limits() -> Limits {
    Limits {
        maximum_message_bytes: 16_777_216,
        maximum_snapshot_products: 10_000,
        maximum_delta_changes: 1_024,
        maximum_waveform_viewport_samples: 262_144,
        journal_capacity: 100_000,
        maximum_monitored_sites: 32,
    }
}

fn service() -> Result<BackendService, Box<dyn Error>> {
    Ok(BackendService::new(
        "service.test",
        "epoch.test",
        ProducerIdentity {
            component: "eew-backend".to_owned(),
            build: BuildIdentity {
                build_id: id("build.test")?,
                commit_sha: "0".repeat(40),
                version: "0.1.0-dev".to_owned(),
                target: "test".to_owned(),
                dirty: false,
            },
            configuration_sha256: Sha256Hex::parse(&"0".repeat(64))?,
        },
        ProtocolTimestamp::parse("2026-08-20T00:00:00Z")?,
        limits(),
    )?)
}

/// The epoch a client believes in before it has been told otherwise.
const OPENING_EPOCH: &str = "epoch.test";

fn command(
    id_text: &str,
    command_type: CommandType,
    arguments: CommandArguments,
) -> Result<Command, Box<dyn Error>> {
    command_in(OPENING_EPOCH, id_text, command_type, arguments)
}

/// One command addressed to a named stream epoch.
///
/// Opening a session starts a new epoch, because the products from the previous
/// one do not belong to the new session. A client learns the new epoch from the
/// snapshot that accompanies the transition and addresses everything after it
/// to that epoch; a test that kept using the opening epoch would be checking
/// the epoch guard rather than the behaviour it names.
fn command_in(
    epoch: &str,
    id_text: &str,
    command_type: CommandType,
    arguments: CommandArguments,
) -> Result<Command, Box<dyn Error>> {
    Ok(Command {
        schema_version: COMMAND_SCHEMA.to_owned(),
        protocol_version: PROTOCOL_VERSION.to_owned(),
        message_id: id(&format!("message.{id_text}"))?,
        command_id: id(id_text)?,
        generated_utc: ProtocolTimestamp::parse("2026-08-20T00:00:00Z")?,
        client_instance_id: id("console.1")?,
        expected_service_instance_id: id("service.test")?,
        expected_stream_epoch: id(epoch)?,
        command_type,
        arguments,
    })
}

/// The epoch the backend moved to when it opened a session.
fn epoch_after_open(outcome: &eew_backend::CommandOutcome) -> Result<String, Box<dyn Error>> {
    Ok(outcome
        .snapshot
        .as_ref()
        .ok_or("opening a session must hand back a coherent snapshot")?
        .stream_epoch
        .as_str()
        .to_owned())
}

#[test]
fn a_verified_session_opens_and_publishes_what_it_holds() -> Result<(), Box<dyn Error>> {
    let scratch = Scratch::new("opens")?;
    let descriptor = write_session(&scratch)?;
    let mut service = service()?;

    let outcome = service.handle(&command(
        "c.open",
        CommandType::OpenVerifiedReplay,
        CommandArguments {
            descriptor_path: Some(descriptor.display().to_string()),
            ..CommandArguments::default()
        },
    )?)?;
    assert_eq!(
        outcome.result.status,
        CommandStatus::Completed,
        "open was rejected: {:?}",
        outcome.result
    );

    // The session is a product, so a console can show what is open without
    // having been told separately.
    let session = service
        .store()
        .products()
        .into_iter()
        .find(|product| product.product_kind == ProductKind::HistoricalSession)
        .ok_or("the open session must be published")?;
    assert_eq!(
        session.payload["session_id"].as_str(),
        Some("session.test.replay")
    );
    assert!(session.payload.get("descriptor_sha256").is_none());
    // Eighteen records read, and none refused: three channels of six.
    assert_eq!(session.payload["records_read"].as_u64(), Some(18));
    assert_eq!(session.payload["records_refused"].as_u64(), Some(0));
    assert_eq!(
        session.payload["scientific_run"]["scientific_path_available"].as_bool(),
        Some(false)
    );
    assert!(
        session.payload["scientific_run"]["scientific_path_unavailable_reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("expected-stream registry")),
        "a raw-only session did not publish why science was unavailable"
    );
    // The evidence class travels with it, so nothing downstream can claim a
    // stronger one than the material supports.
    assert_eq!(
        session.payload["evidence_class"].as_str(),
        Some("synthetic_fault_injection")
    );
    Ok(())
}

#[test]
fn descriptor_digest_matches_exact_opened_bytes_before_replacing_the_active_session()
-> Result<(), Box<dyn Error>> {
    let scratch = Scratch::new("pinned-open")?;
    let path = write_session(&scratch)?;
    let mut bytes = fs::read(&path)?;
    let original = Sha256Hex::parse(&hex(&Sha256::digest(&bytes)))?;
    let mut service = service()?;
    let request = |digest| CommandArguments {
        descriptor_path: Some(path.display().to_string()),
        expected_descriptor_sha256: Some(digest),
        ..CommandArguments::default()
    };
    let opened = service.handle(&command(
        "c.pinned.open",
        CommandType::OpenVerifiedReplay,
        request(original),
    )?)?;
    let epoch = epoch_after_open(&opened)?;
    let previous = opened.snapshot.ok_or("verified archive snapshot")?.products;
    let published = |products: &[eew_protocol::ProductEnvelope]| {
        products
            .iter()
            .find(|product| product.product_kind == ProductKind::HistoricalSession)
            .map(|product| product.payload.clone())
            .ok_or("published historical session")
    };
    let old_session = published(&previous)?;
    assert_eq!(old_session["descriptor_sha256"], original.to_hex());

    // The logical session ID and references survive a bytewise file change.
    bytes.push(b'\n');
    fs::write(&path, &bytes)?;
    let changed = Sha256Hex::parse(&hex(&Sha256::digest(&bytes)))?;
    let rejected = service.handle(&command_in(
        &epoch,
        "c.pinned.refused",
        CommandType::OpenVerifiedReplay,
        request(original),
    )?)?;
    assert_eq!(rejected.result.status, CommandStatus::Rejected);
    assert!(
        rejected
            .result
            .error
            .as_ref()
            .is_some_and(|error| error.message.contains("descriptor SHA-256")),
        "{:?}",
        rejected.result
    );
    assert!(rejected.snapshot.is_none() && rejected.delta.is_none());
    assert_eq!(service.stream_epoch().as_str(), epoch);
    assert_eq!(service.snapshot().products, previous);
    assert_eq!(
        service
            .session()
            .and_then(|s| s.verified.descriptor_origin())
            .map(|(_, hash)| hash),
        Some(original),
    );

    let reopened = service.handle(&command_in(
        &epoch,
        "c.pinned.reopen",
        CommandType::OpenVerifiedReplay,
        request(changed),
    )?)?;
    assert_eq!(reopened.result.status, CommandStatus::Completed);
    assert_ne!(epoch_after_open(&reopened)?, epoch);
    let new_session = published(
        &reopened
            .snapshot
            .ok_or("replacement archive snapshot")?
            .products,
    )?;
    assert_eq!(new_session["session_id"], old_session["session_id"]);
    assert_eq!(new_session["descriptor_sha256"], changed.to_hex());
    Ok(())
}

#[test]
fn external_phase_session_opens_through_backend_without_manufacturing_a_source()
-> Result<(), Box<dyn Error>> {
    let scratch = Scratch::new("external-phases-command")?;
    let path = write_session(&scratch)?;
    let mut descriptor: HistoricalSession = serde_json::from_slice(&fs::read(&path)?)?;
    descriptor.schema_version = eew_backend::HISTORICAL_SESSION_SCHEMA_V3.to_owned();
    let row = "XF TEST HHZ 00 34.0 -118.0 100.0 P c. i 0.8 3.0 0.072";
    let bytes = format!("700001 eq l 2017/1/10,00:00:00.003 34.0 -118.0 10.0 1.2 l 1.0\n{row}\n");
    let phase_path = scratch.directory.join("authored.phase");
    fs::write(&phase_path, bytes.as_bytes())?;
    descriptor.files.push(FileReference {
        metadata_source_url: None,
        kind: ReferenceKind::ExternalStpPhases,
        path: phase_path,
        sha256: hex(&Sha256::digest(bytes.as_bytes())),
        canonical_source: None,
    });
    fs::write(&path, serde_json::to_vec(&descriptor)?)?;
    let mut service = service()?;
    let outcome = service.handle(&command(
        "c.open.phase",
        CommandType::OpenVerifiedReplay,
        CommandArguments {
            descriptor_path: Some(path.display().to_string()),
            ..CommandArguments::default()
        },
    )?)?;
    assert_eq!(outcome.result.status, CommandStatus::Completed);
    let open = service.session().ok_or("session was not retained")?;
    assert_eq!(open.archive.external_phases().len(), 1);
    let input = &open.archive.external_phases()[0];
    assert_eq!(
        input.observation.arrival_utc.unix_nanos(),
        ORIGIN_NANOS + 75_000_000
    );
    // The fixture's intentionally inadmissible metadata still opens counts;
    // its phase cannot become a scientifically supported input.
    assert_eq!(
        input.support,
        eew_backend::external_phase::ExternalPhaseSupport::MissingMetadataEpoch
    );
    assert!(!service.store().products().iter().any(|product| matches!(
        product.product_kind,
        ProductKind::EventHypothesis | ProductKind::SourceRevision | ProductKind::ArrivalField
    )));
    let diagnostics = serde_json::to_string(&eew_backend::bundle(&service))?;
    assert!(!diagnostics.contains(row));
    assert!(!diagnostics.contains("700001"));
    assert!(diagnostics.contains("external_stp_phases"));
    Ok(())
}

#[test]
fn a_viewport_over_synthetic_valid_records_is_bounded_and_says_what_it_is()
-> Result<(), Box<dyn Error>> {
    let scratch = Scratch::new("viewport")?;
    let descriptor = write_session(&scratch)?;
    let mut service = service()?;
    let opened = service.handle(&command(
        "c.open",
        CommandType::OpenVerifiedReplay,
        CommandArguments {
            descriptor_path: Some(descriptor.display().to_string()),
            ..CommandArguments::default()
        },
    )?)?;
    let epoch = epoch_after_open(&opened)?;

    let request = WaveformViewportRequest {
        request_id: id("viewport.1")?,
        canonical_source: "FDSN:XF_TEST_00_H_H_Z".to_owned(),
        representation: WaveformRepresentation::RawCounts,
        start_utc: ProtocolTimestamp::from_utc(eew_domain::UtcTimestamp::from_unix_nanos(
            ORIGIN_NANOS,
        )?),
        end_utc: ProtocolTimestamp::from_utc(eew_domain::UtcTimestamp::from_unix_nanos(
            ORIGIN_NANOS + 6_000_000_000,
        )?),
        maximum_points: 120,
        display_filter: None,
    };
    let outcome = service.handle(&command_in(
        &epoch,
        "c.viewport",
        CommandType::RequestWaveformViewport,
        CommandArguments {
            viewport: Some(request.clone()),
            ..CommandArguments::default()
        },
    )?)?;
    assert_eq!(outcome.result.status, CommandStatus::Completed);

    let published = service
        .store()
        .products()
        .into_iter()
        .find(|product| product.product_kind == ProductKind::WaveformViewport)
        .ok_or("the viewport must be published as a product")?;
    // Six hundred samples asked to fit in a hundred and twenty columns, so it
    // was reduced -- and the response says which method did it rather than
    // leaving a reader to assume.
    assert_eq!(published.payload["input_sample_count"].as_u64(), Some(600));
    assert_eq!(
        published.payload["reduction"].as_str(),
        Some("min_max_envelope")
    );
    assert_eq!(
        published.payload["reduction_method"].as_str(),
        Some(eew_backend::ENVELOPE_METHOD)
    );
    // Counts, and labelled as counts. A viewport that said "physical" here
    // would be a silent unit change.
    assert_eq!(
        published.payload["representation"].as_str(),
        Some("raw_counts")
    );
    assert_eq!(published.payload["units"].as_str(), Some("counts"));

    // Asking again revises the same product rather than creating a second.
    let repeat = service.handle(&command_in(
        &epoch,
        "c.viewport.2",
        CommandType::RequestWaveformViewport,
        CommandArguments {
            viewport: Some(request),
            ..CommandArguments::default()
        },
    )?)?;
    assert_eq!(repeat.result.status, CommandStatus::Completed);
    let viewports = service
        .store()
        .products()
        .into_iter()
        .filter(|product| product.product_kind == ProductKind::WaveformViewport)
        .count();
    assert_eq!(
        viewports, 1,
        "a client panning must revise one viewport, not accumulate them"
    );
    Ok(())
}

#[test]
fn a_viewport_for_a_channel_the_session_does_not_carry_is_refused() -> Result<(), Box<dyn Error>> {
    let scratch = Scratch::new("unknown")?;
    let descriptor = write_session(&scratch)?;
    let mut service = service()?;
    let opened = service.handle(&command(
        "c.open",
        CommandType::OpenVerifiedReplay,
        CommandArguments {
            descriptor_path: Some(descriptor.display().to_string()),
            ..CommandArguments::default()
        },
    )?)?;
    let epoch = epoch_after_open(&opened)?;

    let outcome = service.handle(&command_in(
        &epoch,
        "c.viewport",
        CommandType::RequestWaveformViewport,
        CommandArguments {
            viewport: Some(WaveformViewportRequest {
                request_id: id("viewport.1")?,
                canonical_source: "FDSN:XF_OTHER_00_H_H_Z".to_owned(),
                representation: WaveformRepresentation::RawCounts,
                start_utc: ProtocolTimestamp::from_utc(eew_domain::UtcTimestamp::from_unix_nanos(
                    ORIGIN_NANOS,
                )?),
                end_utc: ProtocolTimestamp::from_utc(eew_domain::UtcTimestamp::from_unix_nanos(
                    ORIGIN_NANOS + 1_000_000_000,
                )?),
                maximum_points: 100,
                display_filter: None,
            }),
            ..CommandArguments::default()
        },
    )?)?;
    // Refused, with the channel named. A client told "completed" for a viewport
    // it never receives would wait for one for ever.
    assert_eq!(outcome.result.status, CommandStatus::Rejected);
    let error = outcome
        .result
        .error
        .ok_or("a rejection carries its reason")?;
    assert!(error.message.contains("FDSN:XF_OTHER_00_H_H_Z"));
    Ok(())
}

#[test]
fn a_verified_mixed_rate_viewport_shows_the_real_gap_and_sample_times() -> Result<(), Box<dyn Error>>
{
    let scratch = Scratch::new("mixed-rate-viewport")?;
    let descriptor = write_session(&scratch)?;
    let mut session: HistoricalSession = serde_json::from_slice(&fs::read(&descriptor)?)?;
    let waveform = session
        .files
        .iter_mut()
        .find(|file| file.canonical_source.as_deref() == Some("FDSN:XF_TEST_00_H_H_Z"))
        .ok_or("missing authored vertical object")?;
    let mut object = Vec::new();
    for (nanosecond, rate, samples) in [
        (0, 20.0, vec![11]),
        (50_000_000, 100.0, vec![22, -33]),
        (90_000_000, 100.0, vec![44]),
    ] {
        let record = MseedRecord::new_v3()
            .with_nslc("XF", "TEST", "00", "HHZ")
            .with_start_time(NanoTime {
                year: 2017,
                day: 10,
                hour: 0,
                minute: 0,
                second: 0,
                nanosecond,
            })
            .with_sample_rate(rate)
            .with_encoding(EncodingFormat::Int32)
            .with_samples(Samples::Int(samples));
        object.extend_from_slice(&encode(&record)?);
    }
    fs::write(&waveform.path, &object)?;
    waveform.sha256 = hex(&Sha256::digest(&object));
    fs::write(&descriptor, serde_json::to_vec(&session)?)?;
    let mut service = service()?;
    let opened = service.handle(&command(
        "c.open",
        CommandType::OpenVerifiedReplay,
        CommandArguments {
            descriptor_path: Some(descriptor.display().to_string()),
            ..CommandArguments::default()
        },
    )?)?;
    assert_eq!(opened.result.status, CommandStatus::Completed);
    let epoch = epoch_after_open(&opened)?;
    let instant = |offset| {
        eew_domain::UtcTimestamp::from_unix_nanos(ORIGIN_NANOS + offset)
            .map(ProtocolTimestamp::from_utc)
    };
    let outcome = service.handle(&command_in(
        &epoch,
        "c.viewport",
        CommandType::RequestWaveformViewport,
        CommandArguments {
            viewport: Some(WaveformViewportRequest {
                request_id: id("viewport.mixed-rate")?,
                canonical_source: "FDSN:XF_TEST_00_H_H_Z".to_owned(),
                representation: WaveformRepresentation::RawCounts,
                start_utc: instant(0)?,
                end_utc: instant(100_000_000)?,
                maximum_points: 10,
                display_filter: None,
            }),
            ..CommandArguments::default()
        },
    )?)?;
    assert_eq!(outcome.result.status, CommandStatus::Completed);
    let product = service
        .store()
        .products()
        .into_iter()
        .find(|product| product.product_kind == ProductKind::WaveformViewport)
        .ok_or("missing published mixed-rate viewport")?;
    let viewport: eew_backend::WaveformViewport = serde_json::from_value(product.payload.clone())?;
    assert_eq!(
        viewport.gaps,
        vec![eew_backend::GapSpan {
            start_unix_nanos: ORIGIN_NANOS + 70_000_000,
            end_exclusive_unix_nanos: ORIGIN_NANOS + 90_000_000,
        }]
    );
    assert_eq!(viewport.reduction, eew_backend::Reduction::MinMaxEnvelope);
    assert_eq!(viewport.units.as_deref(), Some("counts"));
    assert_eq!(viewport.input_sample_count, 4);
    assert!(viewport.samples.is_empty());
    let columns = viewport.columns.iter().map(|column| {
        (
            column.start_unix_nanos - ORIGIN_NANOS,
            column.minimum,
            column.maximum,
            column.sample_count,
        )
    });
    assert_eq!(
        columns.collect::<Vec<_>>(),
        vec![
            (0, 11.0, 11.0, 1),
            (50_000_000, 22.0, 22.0, 1),
            (60_000_000, -33.0, -33.0, 1),
            (90_000_000, 44.0, 44.0, 1),
        ]
    );
    Ok(())
}

#[test]
fn a_month_long_viewport_keeps_late_samples_in_distinct_time_columns() -> Result<(), Box<dyn Error>>
{
    const DAY_NANOS: i64 = 86_400_000_000_000;
    let scratch = Scratch::new("month-viewport")?;
    let descriptor = write_session(&scratch)?;
    let mut session: HistoricalSession = serde_json::from_slice(&fs::read(&descriptor)?)?;
    session.end_exclusive_unix_nanos = ORIGIN_NANOS + 32 * DAY_NANOS;
    let waveform = session
        .files
        .iter_mut()
        .find(|file| file.canonical_source.as_deref() == Some("FDSN:XF_TEST_00_H_H_Z"))
        .ok_or("missing authored vertical object")?;
    let mut object = Vec::new();
    for (day, count) in [(10, 11), (26, -22), (34, 33), (41, 44)] {
        let record = MseedRecord::new_v3()
            .with_nslc("XF", "TEST", "00", "HHZ")
            .with_start_time(NanoTime {
                year: 2017,
                day,
                hour: 0,
                minute: 0,
                second: 0,
                nanosecond: 0,
            })
            .with_sample_rate(100.0)
            .with_encoding(EncodingFormat::Int32)
            .with_samples(Samples::Int(vec![count]));
        object.extend_from_slice(&encode(&record)?);
    }
    fs::write(&waveform.path, &object)?;
    waveform.sha256 = hex(&Sha256::digest(&object));
    fs::write(&descriptor, serde_json::to_vec(&session)?)?;
    let mut service = service()?;
    let opened = service.handle(&command(
        "c.open",
        CommandType::OpenVerifiedReplay,
        CommandArguments {
            descriptor_path: Some(descriptor.display().to_string()),
            ..CommandArguments::default()
        },
    )?)?;
    assert_eq!(opened.result.status, CommandStatus::Completed);
    let viewport = service.viewport(&eew_backend::ViewportRequest {
        canonical_source: "FDSN:XF_TEST_00_H_H_Z".to_owned(),
        representation: eew_backend::Representation::RawCounts,
        start_utc: eew_domain::UtcTimestamp::from_unix_nanos(ORIGIN_NANOS)?,
        end_exclusive_utc: eew_domain::UtcTimestamp::from_unix_nanos(
            session.end_exclusive_unix_nanos,
        )?,
        maximum_points: eew_backend::MAX_VIEWPORT_POINTS,
        display_filter: None,
    })?;
    assert_eq!(viewport.reduction, eew_backend::Reduction::MinMaxEnvelope);
    assert_eq!(viewport.input_sample_count, 4);
    assert_eq!(viewport.gaps.len(), 4);
    let columns = viewport
        .columns
        .iter()
        .map(|column| {
            (
                column.start_unix_nanos - ORIGIN_NANOS,
                column.minimum,
                column.maximum,
                column.sample_count,
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        columns,
        vec![
            (0, 11.0, 11.0, 1),
            (16 * DAY_NANOS, -22.0, -22.0, 1),
            (24 * DAY_NANOS, 33.0, 33.0, 1),
            (31 * DAY_NANOS, 44.0, 44.0, 1),
        ]
    );
    Ok(())
}

#[test]
fn viewport_replies_expire_separately_and_general_catchup_requires_complete_state()
-> Result<(), Box<dyn Error>> {
    let scratch = Scratch::new("viewport-retention-cut")?;
    let path = write_session(&scratch)?;
    let mut service = service()?;
    let opening = service.handle(&command(
        "viewport.cache.open",
        CommandType::OpenVerifiedReplay,
        CommandArguments {
            descriptor_path: Some(path.to_string_lossy().into_owned()),
            ..Default::default()
        },
    )?)?;
    let epoch = epoch_after_open(&opening)?;
    let prior_sequence = service.sequence();
    let original: Vec<_> = service.store().products().into_iter().cloned().collect();
    let mut first = None;
    let mut latest = None;
    for index in 0..24 {
        let request = command_in(
            &epoch,
            &format!("viewport.cache.{index}"),
            CommandType::RequestWaveformViewport,
            CommandArguments {
                viewport: Some(WaveformViewportRequest {
                    request_id: id(&format!("viewport.request.{index}"))?,
                    canonical_source: "FDSN:XF_TEST_00_H_H_Z".to_owned(),
                    representation: WaveformRepresentation::RawCounts,
                    start_utc: ProtocolTimestamp::parse("2017-01-10T00:00:00Z")?,
                    end_utc: ProtocolTimestamp::parse("2017-01-10T00:00:06Z")?,
                    maximum_points: 128,
                    display_filter: None,
                }),
                ..Default::default()
            },
        )?;
        let outcome = service.handle(&request)?;
        assert_eq!(outcome.result.status, CommandStatus::Completed);
        assert!(outcome.delta.is_some());
        if index == 0 {
            first = Some((request.clone(), outcome.clone()));
        }
        latest = Some((request, outcome));
    }
    let stats = service.retention_stats();
    assert_eq!(stats.journal_product_bytes, 0);
    assert!(stats.viewport_reply_bytes <= 16 * 1024 * 1024);
    assert_eq!(stats.viewport_reply_count, 16);
    assert!(
        service
            .store()
            .journal()
            .entries_after(prior_sequence)
            .is_err()
    );
    assert_eq!(
        service
            .store()
            .products()
            .into_iter()
            .filter(|p| p.product_kind != ProductKind::WaveformViewport)
            .cloned()
            .collect::<Vec<_>>(),
        original
    );
    let (last_request, last_outcome) = latest.ok_or("latest request missing")?;
    assert_eq!(service.handle(&last_request)?, last_outcome);
    let (first_request, first_outcome) = first.ok_or("first request missing")?;
    let sequence = service.sequence();
    let recovered = service.handle(&first_request)?;
    assert_eq!(recovered.result, first_outcome.result);
    assert!(recovered.snapshot.is_some());
    assert!(recovered.delta.is_none());
    assert_eq!(service.sequence(), sequence);
    let loaded = service.handle(&command_in(
        &epoch,
        "viewport.cache.bundled",
        CommandType::LoadBundledScenario,
        Default::default(),
    )?)?;
    assert_eq!(loaded.result.status, CommandStatus::Completed);
    assert_eq!(service.retention_stats().viewport_reply_bytes, 0);
    assert_eq!(service.retention_stats().viewport_reply_count, 0);
    Ok(())
}

#[test]
fn a_session_whose_file_changed_is_refused_before_anything_is_drawn() -> Result<(), Box<dyn Error>>
{
    let scratch = Scratch::new("changed")?;
    let descriptor_path = write_session(&scratch)?;
    // Rewrite one waveform object after the descriptor recorded its digest,
    // as an edited or re-downloaded file would be.
    fs::write(scratch.directory.join("HHZ.ms"), channel_object("HHZ", 3)?)?;

    let mut service = service()?;
    let outcome = service.handle(&command(
        "c.open",
        CommandType::OpenVerifiedReplay,
        CommandArguments {
            descriptor_path: Some(descriptor_path.display().to_string()),
            ..CommandArguments::default()
        },
    )?)?;
    assert_eq!(outcome.result.status, CommandStatus::Rejected);
    let error = outcome
        .result
        .error
        .ok_or("a rejection carries its reason")?;
    assert!(
        error.message.contains("hashes to"),
        "the refusal must say the content changed: {}",
        error.message
    );
    // And nothing was opened: a session that failed verification must not be
    // half-open, with some channels readable and others not.
    assert!(service.session().is_none());
    Ok(())
}

#[test]
fn opening_a_session_starts_a_new_stream_the_client_must_follow() -> Result<(), Box<dyn Error>> {
    let scratch = Scratch::new("epoch")?;
    let descriptor = write_session(&scratch)?;
    let mut service = service()?;

    let opened = service.handle(&command(
        "c.open",
        CommandType::OpenVerifiedReplay,
        CommandArguments {
            descriptor_path: Some(descriptor.display().to_string()),
            ..CommandArguments::default()
        },
    )?)?;
    assert_eq!(opened.result.status, CommandStatus::Completed);

    // The demo's products do not belong to this session, so the transition is a
    // new stream rather than more of the old one. A delta would have asked the
    // client to reconcile two unrelated worlds.
    assert!(
        opened.delta.is_none(),
        "a session change is a discontinuity, not an increment"
    );
    let epoch = epoch_after_open(&opened)?;
    assert_ne!(epoch, OPENING_EPOCH);

    // Everything the console can now see came from this session: the session
    // itself, and the state of the input it came from. This descriptor names no
    // external reviewed source, so that is the whole of it.
    let snapshot = opened
        .snapshot
        .as_ref()
        .ok_or("a snapshot accompanies it")?;
    let kinds: std::collections::BTreeSet<_> = snapshot
        .products
        .iter()
        .map(|product| product.product_kind)
        .collect();
    assert_eq!(
        kinds,
        std::collections::BTreeSet::from([ProductKind::FeedHealth, ProductKind::HistoricalSession]),
        "the demo's products must not survive into an archive session"
    );

    // A client that kept addressing the old epoch is refused rather than
    // served: its commands were written against state that no longer exists.
    let stale = service.handle(&command(
        "c.stale",
        CommandType::Play,
        CommandArguments::default(),
    )?)?;
    assert_eq!(stale.result.status, CommandStatus::Rejected);

    // The same command in the new epoch is accepted.
    let current = service.handle(&command_in(
        &epoch,
        "c.current",
        CommandType::Play,
        CommandArguments::default(),
    )?)?;
    assert_eq!(current.result.status, CommandStatus::Completed);
    Ok(())
}

#[test]
fn an_external_reviewed_source_is_told_apart_by_its_geometry() -> Result<(), Box<dyn Error>> {
    let scratch = Scratch::new("external")?;
    // A reference with an authority named for what it is and values that could
    // not be mistaken for a catalogue entry. What is under test is the
    // distinction, not the numbers: this system must never present someone
    // else's reviewed answer as its own, and must never present its own as
    // reviewed.
    let descriptor = write_session_with(
        &scratch,
        Some(ExternalReference {
            authority: "TEST-AUTHORITY".to_owned(),
            event_id: "test.reference".to_owned(),
            origin_unix_nanos: ORIGIN_NANOS + 3_000_000_000,
            latitude_degrees: 12.5,
            longitude_degrees: 34.5,
            depth_km: 7.0,
            magnitude: Some(4.2),
            magnitude_scale: Some("Mw".to_owned()),
        }),
    )?;
    let mut service = service()?;
    service.handle(&command(
        "c.open",
        CommandType::OpenVerifiedReplay,
        CommandArguments {
            descriptor_path: Some(descriptor.display().to_string()),
            ..CommandArguments::default()
        },
    )?)?;

    let published = service
        .store()
        .products()
        .into_iter()
        .find(|product| product.product_kind == ProductKind::SourceRevision)
        .ok_or("the external reference must be published")?;

    // The geometry variant carries the distinction, not the product's name. A
    // console that told the two apart by a naming convention would start
    // presenting a catalogue answer as a detection the first time one changed.
    let geometry = &published.payload["geometry"];
    assert_eq!(
        geometry["representation"].as_str(),
        Some("external_reviewed_source"),
        "an external answer must not be shaped like this system's own"
    );
    assert_eq!(geometry["provider"].as_str(), Some("TEST-AUTHORITY"));

    // The session's evidence class travels with it. A reviewed reference does
    // not upgrade the material it sits beside.
    assert_eq!(
        published.payload["evidence_class"].as_str(),
        Some("synthetic_fault_injection")
    );

    // Final, because this system does not revise another authority's answer.
    assert_eq!(published.lifecycle, eew_protocol::Lifecycle::Final);

    // The authority's magnitude with the authority's scale. A value without its
    // scale is a number that cannot be compared with anything.
    assert_eq!(published.payload["magnitude"]["scale"].as_str(), Some("Mw"));
    Ok(())
}

#[test]
fn final_jma_points_are_bound_to_the_event_and_rewind_with_the_archive()
-> Result<(), Box<dyn Error>> {
    let scratch = Scratch::new("final-jma-bulletin")?;
    let path = write_session_with(
        &scratch,
        Some(ExternalReference {
            authority: "test-catalogue".into(),
            event_id: "event.one".into(),
            origin_unix_nanos: ORIGIN_NANOS,
            latitude_degrees: 27.8,
            longitude_degrees: 140.5,
            depth_km: 664.0,
            magnitude: None,
            magnitude_scale: None,
        }),
    )?;
    let mut descriptor: HistoricalSession = serde_json::from_slice(&fs::read(&path)?)?;
    descriptor.schema_version = "eew.historical-session/6".into();
    let original = serde_json::json!({
        "schema_version":eew_products::jma_bulletin::SCHEMA,"catalog_event_id":"event.one",
        "bulletin_sha256":"a".repeat(64),"station_epochs_sha256":"b".repeat(64),
        "stations":[{"code":"1234567","name":"Test site","latitude_deg":35.3,"longitude_deg":139.25,"class":"5 upper"}]
    });
    let file = scratch.directory.join("bulletin.json");
    let bytes = serde_json::to_vec(&original)?;
    fs::write(&file, &bytes)?;
    descriptor.files.push(FileReference {
        kind: ReferenceKind::ReviewedJmaIntensities,
        path: file.clone(),
        sha256: hex(&Sha256::digest(&bytes)),
        canonical_source: None,
        metadata_source_url: None,
    });
    fs::write(&path, serde_json::to_vec(&descriptor)?)?;
    let open = CommandArguments {
        descriptor_path: Some(path.display().to_string()),
        ..Default::default()
    };
    let mut service = service()?;
    let outcome = service.handle(&command(
        "c.jma-open",
        CommandType::OpenVerifiedReplay,
        open.clone(),
    )?)?;
    assert_eq!(outcome.result.status, CommandStatus::Completed);
    let mut epoch = epoch_after_open(&outcome)?;
    for (index, (time, visible)) in [
        (5_999_999_999, false),
        (6_000_000_000, true),
        (1, false),
        (6_000_000_000, true),
    ]
    .into_iter()
    .enumerate()
    {
        let result = service.handle(&command_in(
            &epoch,
            &format!("c.jma-seek.{index}"),
            CommandType::Seek,
            CommandArguments {
                seek_position_ns: Some(time),
                ..Default::default()
            },
        )?)?;
        assert_eq!(result.result.status, CommandStatus::Completed);
        let snapshot = service.snapshot();
        epoch = snapshot.stream_epoch.as_str().to_owned();
        let found = snapshot
            .products
            .iter()
            .find(|p| p.payload_schema_version == eew_products::jma_bulletin::SCHEMA);
        assert_eq!(found.map(|p| &p.payload), visible.then_some(&original));
        if let Some(p) = found {
            assert_eq!(p.lifecycle, eew_protocol::Lifecycle::Final);
            let metadata = snapshot
                .products
                .iter()
                .find(|p| p.product_id.as_str() == "session.open")
                .ok_or("session")?;
            assert_eq!(
                metadata.payload["jma_bulletin"]["payload_sha256"],
                hex(&Sha256::digest(serde_json::to_vec(&p.payload)?))
            );
            assert_eq!(
                p.lineage[0].sha256.ok_or("parent hash")?.to_hex(),
                hex(&Sha256::digest(serde_json::to_vec(&metadata.payload)?))
            );
        }
    }
    descriptor
        .external_reference
        .as_mut()
        .ok_or("event")?
        .event_id = "event.two".into();
    fs::write(&path, serde_json::to_vec(&descriptor)?)?;
    let rejected = service.handle(&command_in(
        &epoch,
        "c.jma-wrong-event",
        CommandType::OpenVerifiedReplay,
        open,
    )?)?;
    assert_eq!(rejected.result.status, CommandStatus::Rejected);
    assert_eq!(service.snapshot().stream_epoch.as_str(), epoch);
    Ok(())
}
