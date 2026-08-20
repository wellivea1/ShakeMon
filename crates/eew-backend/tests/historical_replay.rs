//! Opening a real historical session and drawing from it.
//!
//! The fixture is synthesised here rather than checked in: real miniSEED
//! records encoded at test time, written to a scratch directory, and referenced
//! by a session descriptor with their true digests. No provider bytes enter the
//! repository, and the path a user takes — verify, open, ask for a viewport —
//! is the path these run.

use std::{error::Error, fs, path::PathBuf};

use eew_backend::{
    BackendService, FileReference, HISTORICAL_SESSION_SCHEMA, HistoricalSession, ReferenceKind,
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
    let mut files = Vec::new();
    let mut channels = Vec::new();
    for channel in ["HHZ", "HHN", "HHE"] {
        let bytes = channel_object(channel, 6)?;
        let path = scratch.directory.join(format!("{channel}.ms"));
        fs::write(&path, &bytes)?;
        let source = format!("FDSN:XF_TEST_00_H_H_{}", &channel[2..]);
        channels.push(source.clone());
        files.push(FileReference {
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
        kind: ReferenceKind::StationMetadata,
        path: metadata_path,
        sha256: hex(&Sha256::digest(metadata)),
        canonical_source: None,
    });

    let descriptor = HistoricalSession {
        schema_version: HISTORICAL_SESSION_SCHEMA.to_owned(),
        session_id: "session.test.replay".to_owned(),
        evidence_class: "historical_scientific_replay".to_owned(),
        provider: "test-provider".to_owned(),
        endpoint: "test-endpoint".to_owned(),
        start_unix_nanos: ORIGIN_NANOS,
        end_exclusive_unix_nanos: ORIGIN_NANOS + 6_000_000_000,
        channels,
        files,
        external_reference: None,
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

fn command(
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
        expected_stream_epoch: id("epoch.test")?,
        command_type,
        arguments,
    })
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
            session_id: Some(id(&descriptor.display().to_string())?),
            ..CommandArguments::default()
        },
    )?)?;
    assert_eq!(outcome.result.status, CommandStatus::Completed);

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
    // Eighteen records read, and none refused: three channels of six.
    assert_eq!(session.payload["records_read"].as_u64(), Some(18));
    assert_eq!(session.payload["records_refused"].as_u64(), Some(0));
    // The evidence class travels with it, so nothing downstream can claim a
    // stronger one than the material supports.
    assert_eq!(
        session.payload["evidence_class"].as_str(),
        Some("historical_scientific_replay")
    );
    Ok(())
}

#[test]
fn a_viewport_over_real_records_is_bounded_and_says_what_it_is() -> Result<(), Box<dyn Error>> {
    let scratch = Scratch::new("viewport")?;
    let descriptor = write_session(&scratch)?;
    let mut service = service()?;
    service.handle(&command(
        "c.open",
        CommandType::OpenVerifiedReplay,
        CommandArguments {
            session_id: Some(id(&descriptor.display().to_string())?),
            ..CommandArguments::default()
        },
    )?)?;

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
    };
    let outcome = service.handle(&command(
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
    let repeat = service.handle(&command(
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
    service.handle(&command(
        "c.open",
        CommandType::OpenVerifiedReplay,
        CommandArguments {
            session_id: Some(id(&descriptor.display().to_string())?),
            ..CommandArguments::default()
        },
    )?)?;

    let outcome = service.handle(&command(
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
            session_id: Some(id(&descriptor_path.display().to_string())?),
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
