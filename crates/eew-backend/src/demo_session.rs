//! Writes a synthetic historical session, so the alpha can be tried without
//! private data.
//!
//! The repository holds no provider waveforms and must not, so a tester who
//! wants to exercise the historical path has nothing to open. This writes real
//! miniSEED objects for a three-component station, hashes them, and emits a
//! session descriptor that references them -- the same path a real session
//! takes, with material that belongs to nobody.
//!
//! What it produces is **synthetic**. The signal is a decaying sinusoid, not a
//! recording, and the session says so: its evidence class is
//! `synthetic_fault_injection`, which is what it is, and every product derived
//! from it inherits that.
//!
//! No external reviewed source is fabricated for it. A magnitude and an origin
//! attached to an invented signal would be a manufactured catalogue value, and
//! labelling the authority "synthetic" does not stop a reader from reading a
//! number. That overlay is available only when a real descriptor supplies one.
//!
//! This lives in the library rather than in the example beside it because the
//! descriptor it writes is the one artefact a tester is handed, and it has been
//! silently unopenable before. Here it is built and opened by the suite.

use std::{
    fs,
    path::{Path, PathBuf},
};

use miniseed_rs::{EncodingFormat, MseedRecord, NanoTime, Samples, encode};
use sha2::{Digest, Sha256};

use crate::historical::{
    FileReference, HISTORICAL_SESSION_SCHEMA, HistoricalSession, ReferenceKind,
};

/// 2017-01-10T00:00:00Z. An arbitrary instant inside the supported range.
pub const ORIGIN_NANOS: i64 = 1_484_006_400_000_000_000;

/// Seconds of signal per channel.
const SECONDS: u8 = 20;

/// Where the synthetic transient begins, in seconds from the start.
const ONSET_S: f64 = 6.0;

/// Samples per second in the generated records.
const RATE_HZ: usize = 100;

/// Why a demo session could not be written.
#[derive(Debug, thiserror::Error)]
pub enum DemoError {
    #[error("{path} could not be written: {reason}")]
    Unwritable { path: PathBuf, reason: String },
    #[error("a record could not be encoded: {reason}")]
    Unencodable { reason: String },
    #[error("the descriptor could not be serialized: {reason}")]
    Unserializable { reason: String },
    #[error("{path} has no usable file name")]
    Unnamable { path: PathBuf },
}

/// What was written, so a caller can say where it put things.
#[derive(Clone, Debug)]
pub struct WrittenSession {
    /// The descriptor to open.
    pub descriptor: PathBuf,
    /// Every file written, descriptor included.
    pub files: Vec<PathBuf>,
}

/// Writes a complete synthetic session into `directory`.
///
/// # Errors
///
/// Returns [`DemoError`] when the directory cannot be written to, a record
/// cannot be encoded, or the descriptor cannot be serialized.
pub fn write(directory: &Path) -> Result<WrittenSession, DemoError> {
    fs::create_dir_all(directory).map_err(|error| DemoError::Unwritable {
        path: directory.to_path_buf(),
        reason: error.to_string(),
    })?;

    let mut written = Vec::new();
    let mut references = Vec::new();
    let mut channels = Vec::new();
    // Three components with different phase, so the lanes in the waveform view
    // are visibly different traces rather than three copies of one.
    for (channel, phase) in [("HHZ", 0.0_f64), ("HHN", 1.1), ("HHE", 2.2)] {
        let object = channel_object(channel, phase)?;
        let path = directory.join(format!("{channel}.ms"));
        write_file(&path, &object)?;
        let source = format!("FDSN:XF_DEMO_00_H_H_{}", &channel[2..]);
        channels.push(source.clone());
        references.push(FileReference {
            metadata_source_url: None,
            kind: ReferenceKind::WaveformObject,
            // The file's own name, not the absolute path it happens to sit at
            // today. A descriptor that named this machine's directories would
            // stop working the moment the folder moved, and would carry a local
            // user name into anything the tester sent back.
            path: relative(&path)?,
            sha256: hex(&Sha256::digest(&object)),
            canonical_source: Some(source),
        });
        written.push(path);
    }

    // A minimal StationXML document. A session requires metadata, and this says
    // only that a document was supplied: it carries no response, so nothing
    // downstream can claim a physical unit from it.
    let metadata = b"<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
        <FDSNStationXML xmlns=\"http://www.fdsn.org/xml/station/1\" schemaVersion=\"1.2\">\n\
        <Source>synthetic-demo</Source><Created>2026-08-20T00:00:00Z</Created>\n\
        </FDSNStationXML>\n";
    let metadata_path = directory.join("station.xml");
    write_file(&metadata_path, metadata)?;
    references.push(FileReference {
        metadata_source_url: None,
        kind: ReferenceKind::StationMetadata,
        path: relative(&metadata_path)?,
        sha256: hex(&Sha256::digest(metadata)),
        canonical_source: None,
    });
    written.push(metadata_path);

    let descriptor = HistoricalSession {
        metadata_parser_identity: None,
        station_motion_development: None,
        system_source_development: None,
        station_processing: None,
        source_development: None,
        schema_version: HISTORICAL_SESSION_SCHEMA.to_owned(),
        session_id: "demo.synthetic.local".to_owned(),
        // What it actually is. A synthetic fixture that reached a report
        // claiming historical replay would be a stronger claim than the
        // material supports.
        evidence_class: "synthetic_fault_injection".to_owned(),
        provider: "local-generator".to_owned(),
        endpoint: "local-generator".to_owned(),
        // The reserved invalid domain, deliberately. This metadata was
        // generated by this repository and retrieved from nowhere; a plausible
        // host here would claim a provenance that does not exist.
        metadata_source_url: Some("https://example.invalid/demo/stationxml".to_owned()),
        start_unix_nanos: ORIGIN_NANOS,
        end_exclusive_unix_nanos: ORIGIN_NANOS + i64::from(SECONDS) * 1_000_000_000,
        channels,
        files: references,
        expected_stream_registry: None,
        external_reference: None,
    };
    let descriptor_path = directory.join("session.json");
    let body =
        serde_json::to_vec_pretty(&descriptor).map_err(|error| DemoError::Unserializable {
            reason: error.to_string(),
        })?;
    write_file(&descriptor_path, &body)?;
    written.push(descriptor_path.clone());

    Ok(WrittenSession {
        descriptor: descriptor_path,
        files: written,
    })
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<(), DemoError> {
    fs::write(path, bytes).map_err(|error| DemoError::Unwritable {
        path: path.to_path_buf(),
        reason: error.to_string(),
    })
}

/// The file's own name, as a path the descriptor can carry.
///
/// It must resolve to a `str`: an `OsStr` serializes as a platform-tagged
/// structure, and a descriptor carrying one is refused by the reader with a
/// type error rather than opened.
fn relative(path: &Path) -> Result<PathBuf, DemoError> {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(PathBuf::from)
        .ok_or_else(|| DemoError::Unnamable {
            path: path.to_path_buf(),
        })
}

/// One channel's worth of consecutive one-second records.
fn channel_object(channel: &str, phase: f64) -> Result<Vec<u8>, DemoError> {
    let mut object = Vec::new();
    for second in 0..SECONDS {
        let samples: Vec<i32> = (0..RATE_HZ)
            .map(|index| {
                #[expect(
                    clippy::cast_precision_loss,
                    reason = "the index is bounded by the sample rate"
                )]
                let offset = index as f64 / RATE_HZ as f64;
                sample_at(f64::from(second) + offset, phase)
            })
            .collect();
        let record = MseedRecord::new_v3()
            .with_nslc("XF", "DEMO", "00", channel)
            .with_start_time(NanoTime {
                year: 2017,
                day: 10,
                hour: 0,
                minute: 0,
                second,
                nanosecond: 0,
            })
            .with_sample_rate(100.0)
            .with_encoding(EncodingFormat::Int32)
            .with_samples(Samples::Int(samples));
        object.extend_from_slice(&encode(&record).map_err(|error| DemoError::Unencodable {
            reason: error.to_string(),
        })?);
    }
    Ok(object)
}

/// A quiet background with a decaying transient after the onset.
///
/// Not a model of anything. It exists so a waveform lane has something with
/// visible structure in it rather than a flat line.
#[expect(
    clippy::cast_possible_truncation,
    reason = "the value is bounded by the amplitude below i32's range"
)]
fn sample_at(seconds: f64, phase: f64) -> i32 {
    let envelope = if seconds > ONSET_S {
        (-(seconds - ONSET_S) / 3.0).exp()
    } else {
        0.02
    };
    ((seconds * 9.0 + phase).sin() * 12_000.0 * envelope) as i32
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::write;

    struct Scratch {
        directory: std::path::PathBuf,
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            drop(std::fs::remove_dir_all(&self.directory));
        }
    }

    #[test]
    fn what_a_tester_is_handed_opens() {
        let scratch = Scratch {
            directory: std::env::temp_dir().join("eew-demo-session-opens"),
        };
        drop(std::fs::remove_dir_all(&scratch.directory));
        let written = write(&scratch.directory).expect("the generator writes a session");

        // The claim is not that the generator ran. It is that the descriptor it
        // wrote verifies, which is the whole of what it is for: this exact path
        // has been unopenable before while the generator reported success.
        let mut session = crate::historical::verify_file_path(&written.descriptor)
            .expect("the written descriptor verifies");
        assert_eq!(session.descriptor().channels.len(), 3);
        assert!(
            session.descriptor().external_reference.is_none(),
            "no reviewed source is invented for a synthetic signal"
        );

        // And it holds admitted samples for every channel it names, so a
        // waveform lane is not empty.
        let read = crate::archive::read_session(&mut session).expect("the archive admits");
        assert_eq!(read.records_read(), 60);
        assert_eq!(read.refused_count(), 0);
    }

    #[test]
    fn references_are_relative_so_the_directory_can_move() {
        let scratch = Scratch {
            directory: std::env::temp_dir().join("eew-demo-session-relative"),
        };
        drop(std::fs::remove_dir_all(&scratch.directory));
        let written = write(&scratch.directory).expect("the generator writes a session");
        let body = std::fs::read_to_string(&written.descriptor).expect("readable");
        let parsed: serde_json::Value = serde_json::from_str(&body).expect("valid JSON");

        for file in parsed["files"].as_array().expect("files is an array") {
            let path = file["path"].as_str().expect("a path is a string");
            assert!(
                !path.contains('\\') && !path.contains('/'),
                "a descriptor must not carry this machine's directories: {path}"
            );
        }
    }
}
