//! Builds a synthetic historical session, so the alpha can be tried without
//! private data.
//!
//! The repository holds no provider waveforms and must not, so a tester who
//! wants to exercise the historical path has nothing to open. This writes real
//! miniSEED objects for a three-component station, hashes them, and emits a
//! session descriptor that references them — the same path a real session takes,
//! with material that belongs to nobody.
//!
//! What it produces is **synthetic**. The signal is a decaying sinusoid, not a
//! recording, and the session says so: its evidence class is
//! `synthetic_fault_injection`, which is what it is, and every product derived
//! from it inherits that.
//!
//! ```text
//! cargo run -p eew-backend --example make_demo_session -- <directory>
//! cargo xtask alpha <directory>/session.json
//! ```

// A generator reports where it put things; that is the whole of its job.
#![allow(
    clippy::print_stdout,
    reason = "a generator tells the caller what it wrote"
)]

use std::{error::Error, fs, path::PathBuf};

use miniseed_rs::{EncodingFormat, MseedRecord, NanoTime, Samples, encode};
use sha2::{Digest, Sha256};

/// 2017-01-10T00:00:00Z. An arbitrary instant inside the supported range.
const ORIGIN_NANOS: i64 = 1_484_006_400_000_000_000;

/// Seconds of signal per channel.
const SECONDS: u8 = 20;

/// Where the synthetic transient begins, in seconds from the start.
const ONSET_S: f64 = 6.0;

fn main() -> Result<(), Box<dyn Error>> {
    let directory = PathBuf::from(
        std::env::args()
            .nth(1)
            .ok_or("usage: make_demo_session <directory>")?,
    );
    fs::create_dir_all(&directory)?;

    let mut files = Vec::new();
    let mut channels = Vec::new();
    // Three components with different phase, so the lanes in the waveform view
    // are visibly different traces rather than three copies of one.
    for (channel, phase) in [("HHZ", 0.0_f64), ("HHN", 1.1), ("HHE", 2.2)] {
        let object = channel_object(channel, phase)?;
        let path = directory.join(format!("{channel}.ms"));
        fs::write(&path, &object)?;
        let source = format!("FDSN:XF_DEMO_00_H_H_{}", &channel[2..]);
        channels.push(source.clone());
        files.push(serde_json::json!({
            "kind": "waveform_object",
            "path": path,
            "sha256": hex(&Sha256::digest(&object)),
            "canonical_source": source,
        }));
        println!("wrote {}", path.display());
    }

    // A minimal StationXML document. A session requires metadata, and this
    // says only that a document was supplied: it carries no response, so
    // nothing downstream can claim a physical unit from it.
    let metadata = b"<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
        <FDSNStationXML xmlns=\"http://www.fdsn.org/xml/station/1\" schemaVersion=\"1.2\">\n\
        <Source>synthetic-demo</Source><Created>2026-08-20T00:00:00Z</Created>\n\
        </FDSNStationXML>\n";
    let metadata_path = directory.join("station.xml");
    fs::write(&metadata_path, metadata)?;
    files.push(serde_json::json!({
        "kind": "station_metadata",
        "path": metadata_path,
        "sha256": hex(&Sha256::digest(metadata)),
    }));

    let session = serde_json::json!({
        "schema_version": "eew.historical-session/1",
        "session_id": "demo.synthetic.local",
        // What it actually is. A synthetic fixture that reached a report
        // claiming historical replay would be a stronger claim than the
        // material supports.
        "evidence_class": "synthetic_fault_injection",
        "provider": "local-generator",
        "endpoint": "local-generator",
        "start_unix_nanos": ORIGIN_NANOS,
        "end_exclusive_unix_nanos": ORIGIN_NANOS + i64::from(SECONDS) * 1_000_000_000,
        "channels": channels,
        "files": files,
        // A reference the console will label as external and not as a
        // detection. The values are invented, which is why the authority is
        // named for what it is.
        "external_reference": {
            "authority": "SYNTHETIC-CATALOG",
            "event_id": "demo2017010a",
            "origin_unix_nanos": ORIGIN_NANOS + 6_000_000_000,
            "latitude_degrees": 35.77,
            "longitude_degrees": -117.60,
            "depth_km": 8.0,
            "magnitude": 5.4,
            "magnitude_scale": "Mw"
        }
    });
    let session_path = directory.join("session.json");
    fs::write(&session_path, serde_json::to_vec_pretty(&session)?)?;
    println!("wrote {}", session_path.display());
    println!("try it: cargo xtask alpha {}", session_path.display());
    Ok(())
}

/// One channel's worth of consecutive one-second records.
fn channel_object(channel: &str, phase: f64) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut object = Vec::new();
    for second in 0..SECONDS {
        let samples: Vec<i32> = (0..100)
            .map(|index| sample_at(f64::from(second) + f64::from(index) / 100.0, phase))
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
        object.extend_from_slice(&encode(&record)?);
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
