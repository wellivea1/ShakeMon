//! The bundled scenario produces the same journal and the same final state
//! every time, and says so in a number.
//!
//! Determinism is claimed all over this project; this is where the demo's copy
//! of the claim is actually checked. Two runs are hashed and compared, and the
//! original Windows/MSVC hashes remain pinned. Every platform compares the
//! complete published structure to that frozen trace, using the established
//! product reference bound only for explicitly calculated numbers. Native
//! transcendental functions can differ by a few ULP across platforms; structure,
//! metadata, categorical decisions and same-runtime repeatability stay exact.
//!
//! The pinned values are not a scientific result. They are a fingerprint of a
//! fixture, and their only job is to make an unintended change loud.

use std::{error::Error, fs::OpenOptions, io, path::Path};

use eew_backend::scenario::DemoExtent;
use eew_backend::{BackendService, DURATION_NS};
use eew_protocol::{
    BuildIdentity, Limits, OpaqueId, ProducerIdentity, ProtocolTimestamp, Sha256Hex,
};
use sha2::{Digest, Sha256};

#[path = "support/bundled_demo_reference.rs"]
mod bundled_demo_reference;

const WINDOWS_REFERENCE: &str =
    include_str!("../../../tests/fixtures/bundled-demo-fingerprint/v3/windows-msvc.json");

#[derive(Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Fingerprints {
    journal: String,
    final_snapshot: String,
    pre_decision_snapshot: String,
    pre_lifecycle_snapshot: String,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Playback {
    fingerprints: Fingerprints,
    // Retain the exact serialized strings used by the hashers. Parsing numbers
    // again must not change the bytes that a diagnostic claims to explain.
    journal: Vec<String>,
    final_snapshot: String,
    pre_decision_snapshot: String,
    pre_lifecycle_snapshot: String,
}

#[derive(serde::Serialize)]
struct Trace<'a> {
    evidence_class: &'static str,
    runtime_os: &'static str,
    runtime_arch: &'static str,
    playback: &'a Playback,
}

fn write_trace(path: &Path, playback: &Playback) -> Result<(), Box<dyn Error>> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent)?;
    }
    let file = OpenOptions::new().write(true).create_new(true).open(path)?;
    serde_json::to_writer_pretty(
        file,
        &Trace {
            evidence_class: eew_backend::scenario::EVIDENCE_CLASS,
            runtime_os: std::env::consts::OS,
            runtime_arch: std::env::consts::ARCH,
            playback,
        },
    )?;
    Ok(())
}

/// The journal hash of a full bundled play-through.
const EXPECTED_JOURNAL_SHA256: &str =
    "f58226db7acf004e67ace0aae8d0d67d4cd96e6999481b07f61f9b81cd5fdd31";

/// The final snapshot advertises acknowledged event and decision payloads.
const EXPECTED_FINAL_SNAPSHOT_SHA256: &str =
    "0ca2071c83092504fbe3372404deeb5b58fa9b46ddd4a2d1851eaa87ae8295c7";
const EXPECTED_PRE_DECISION_SNAPSHOT_SHA256: &str =
    "820c09d340d88d7bee7b22e7b5be3ed3697b017f752f8cf01d47e9aed8426570";
/// Removing only that capability must reproduce the previous fixture exactly.
const EXPECTED_PRE_LIFECYCLE_SNAPSHOT_SHA256: &str =
    "bd05bf2c943075ac53339ae5a91645deeaef2bcd60e2f95e1b0e1a86460769fe";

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

fn service(extent: DemoExtent) -> Result<BackendService, Box<dyn Error>> {
    Ok(BackendService::new_with_demo_extent(
        "service.demo.1",
        "epoch.demo.1",
        ProducerIdentity {
            component: "eew-backend".to_owned(),
            build: BuildIdentity {
                build_id: id("build.test")?,
                commit_sha: "0".repeat(40),
                version: "0.1.0-dev".to_owned(),
                target: "x86_64-pc-windows-msvc".to_owned(),
                dirty: false,
            },
            configuration_sha256: Sha256Hex::parse(&"0".repeat(64))?,
        },
        ProtocolTimestamp::parse("2026-08-20T00:00:00Z")?,
        limits(),
        extent,
    )?)
}

/// Runs the whole scenario and hashes every delta it produced, in order.
///
/// Hashing the deltas rather than the store is deliberate: the deltas are what
/// a client is told, and two runs that reached the same final state by
/// different routes would be a difference worth catching.
fn play_through(extent: DemoExtent) -> Result<Playback, Box<dyn Error>> {
    let mut service = service(extent)?;
    let mut journal = Sha256::new();
    journal.update(b"eew.bundled-scenario.journal/3\0");
    let mut journal_entries = Vec::new();

    let mut at = 0_u64;
    while at < DURATION_NS {
        at += 1_000_000_000;
        if let Some(delta) = service.advance_to(at)? {
            let serialized = serde_json::to_string(&delta)?;
            journal.update(serialized.as_bytes());
            journal_entries.push(serialized);
        }
    }

    let mut snapshot = Sha256::new();
    snapshot.update(b"eew.bundled-scenario.final-snapshot/3\0");
    let mut final_state = service.snapshot();
    // The message identity counts messages, so it differs between a run that
    // snapshots once and one that snapshots twice. It is not part of what the
    // state *is*, so it is excluded rather than pinned.
    final_state.message_id = id("message.pinned")?;
    let final_snapshot = serde_json::to_string(&final_state)?;
    snapshot.update(final_snapshot.as_bytes());
    let mut previous = final_state;
    previous
        .capabilities
        .product_schema_versions
        .retain(|schema| schema != eew_backend::decision::DECISION_VIEW_SCHEMA);
    let mut previous_decision_hash = Sha256::new();
    previous_decision_hash.update(b"eew.bundled-scenario.final-snapshot/3\0");
    let pre_decision_snapshot = serde_json::to_string(&previous)?;
    previous_decision_hash.update(pre_decision_snapshot.as_bytes());
    previous
        .capabilities
        .product_schema_versions
        .retain(|schema| schema != eew_backend::lifecycle::LIFECYCLE_VIEW_SCHEMA);
    let mut previous_hash = Sha256::new();
    previous_hash.update(b"eew.bundled-scenario.final-snapshot/3\0");
    let pre_lifecycle_snapshot = serde_json::to_string(&previous)?;
    previous_hash.update(pre_lifecycle_snapshot.as_bytes());

    Ok(Playback {
        fingerprints: Fingerprints {
            journal: hex(&journal.finalize()),
            final_snapshot: hex(&snapshot.finalize()),
            pre_decision_snapshot: hex(&previous_decision_hash.finalize()),
            pre_lifecycle_snapshot: hex(&previous_hash.finalize()),
        },
        journal: journal_entries,
        final_snapshot,
        pre_decision_snapshot,
        pre_lifecycle_snapshot,
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn reference_playback() -> Result<Playback, Box<dyn Error>> {
    assert_eq!(
        hex(&Sha256::digest(WINDOWS_REFERENCE.as_bytes())),
        "003497a4958630e5de3c8a57fe41dc65c67ada0f0d45492e6904a9cb8effd30d",
        "the exact authored reference trace changed"
    );
    let trace: serde_json::Value = serde_json::from_str(WINDOWS_REFERENCE)?;
    Ok(serde_json::from_value(trace["playback"].clone())?)
}

fn compare_playback(reference: &Playback, actual: &Playback) -> Result<(), Box<dyn Error>> {
    if reference.journal.len() != actual.journal.len() {
        return Err("demo journal length differs".into());
    }
    for (expected, actual) in reference.journal.iter().zip(&actual.journal).chain([
        (&reference.final_snapshot, &actual.final_snapshot),
        (
            &reference.pre_decision_snapshot,
            &actual.pre_decision_snapshot,
        ),
        (
            &reference.pre_lifecycle_snapshot,
            &actual.pre_lifecycle_snapshot,
        ),
    ]) {
        bundled_demo_reference::compare(
            &serde_json::from_str(expected)?,
            &serde_json::from_str(actual)?,
        )
        .map_err(|error| -> Box<dyn Error> { error.into() })?;
    }
    Ok(())
}

#[test]
fn two_runs_of_the_bundled_scenario_agree() -> Result<(), Box<dyn Error>> {
    let first = play_through(DemoExtent::RegionalV2)?;
    let second = play_through(DemoExtent::RegionalV2)?;
    assert_eq!(
        first.fingerprints, second.fingerprints,
        "the bundled scenario is not deterministic between runs"
    );
    Ok(())
}

#[test]
fn the_bundled_scenario_matches_its_pinned_reference() -> Result<(), Box<dyn Error>> {
    let playback = play_through(DemoExtent::ReferenceV1)?;
    if let Some(path) = std::env::var_os("EEW_BUNDLED_DEMO_TRACE_PATH") {
        // Export before any assertion so every fingerprint and product survives
        // a mismatch. This path is test-only and contains the authored demo.
        write_trace(Path::new(&path), &playback)?;
    }
    let reference = reference_playback()?;
    compare_playback(&reference, &playback)?;
    if let Some(path) = std::env::var_os("EEW_BUNDLED_DEMO_COMPARE_TRACE_PATH") {
        // Additional engineering check on a retained native trace. It never
        // replaces the actual runtime comparison above or the pinned checks.
        let trace: serde_json::Value = serde_json::from_slice(&std::fs::read(path)?)?;
        compare_playback(
            &reference,
            &serde_json::from_value(trace["playback"].clone())?,
        )?;
    }
    // The fixture producer was explicitly Windows/MSVC. Every platform checks
    // the immutable original pins; that platform also checks its live bytes.
    assert_pinned_fingerprints(&reference.fingerprints);
    if cfg!(all(
        target_os = "windows",
        target_arch = "x86_64",
        target_env = "msvc"
    )) {
        assert_pinned_fingerprints(&playback.fingerprints);
    }
    Ok(())
}

fn assert_pinned_fingerprints(fingerprints: &Fingerprints) {
    assert_eq!(
        fingerprints.pre_decision_snapshot, EXPECTED_PRE_DECISION_SNAPSHOT_SHA256,
        "the previous fixture must differ only by decision payload advertisement"
    );
    assert_eq!(
        fingerprints.pre_lifecycle_snapshot, EXPECTED_PRE_LIFECYCLE_SNAPSHOT_SHA256,
        "the previous fixture must differ only by the new payload advertisement"
    );
    assert_eq!(
        fingerprints.journal, EXPECTED_JOURNAL_SHA256,
        "the demo's journal changed; update EXPECTED_JOURNAL_SHA256 deliberately"
    );
    assert_eq!(
        fingerprints.final_snapshot, EXPECTED_FINAL_SNAPSHOT_SHA256,
        "the demo's final state changed; update EXPECTED_FINAL_SNAPSHOT_SHA256 deliberately"
    );
}

#[test]
fn trace_export_preserves_hashed_bytes_and_refuses_overwrite() -> Result<(), Box<dyn Error>> {
    let temporary = tempfile::TempDir::new()?;
    let path = temporary.path().join("diagnostics/playback.json");
    let playback = play_through(DemoExtent::RegionalV2)?;
    write_trace(&path, &playback)?;
    let original = std::fs::read(&path)?;
    let trace: serde_json::Value = serde_json::from_slice(&original)?;
    assert_eq!(trace["evidence_class"], "synthetic_reference");
    assert_eq!(trace["runtime_os"], std::env::consts::OS);
    assert_eq!(trace["runtime_arch"], std::env::consts::ARCH);
    let recorded = &trace["playback"];
    assert_eq!(
        recorded["journal"],
        serde_json::to_value(&playback.journal)?
    );
    for (name, serialized, fingerprint) in [
        (
            "final_snapshot",
            &playback.final_snapshot,
            &playback.fingerprints.final_snapshot,
        ),
        (
            "pre_decision_snapshot",
            &playback.pre_decision_snapshot,
            &playback.fingerprints.pre_decision_snapshot,
        ),
        (
            "pre_lifecycle_snapshot",
            &playback.pre_lifecycle_snapshot,
            &playback.fingerprints.pre_lifecycle_snapshot,
        ),
    ] {
        let recorded_bytes = recorded[name].as_str().ok_or("missing snapshot bytes")?;
        assert_eq!(recorded_bytes, serialized);
        let mut hash = Sha256::new();
        hash.update(b"eew.bundled-scenario.final-snapshot/3\0");
        hash.update(recorded_bytes.as_bytes());
        assert_eq!(hex(&hash.finalize()), *fingerprint);
    }
    let mut hash = Sha256::new();
    hash.update(b"eew.bundled-scenario.journal/3\0");
    for entry in recorded["journal"].as_array().ok_or("missing journal")? {
        hash.update(entry.as_str().ok_or("missing journal bytes")?.as_bytes());
    }
    assert_eq!(hex(&hash.finalize()), playback.fingerprints.journal);
    let error = write_trace(&path, &playback)
        .err()
        .ok_or("trace was overwritten")?;
    assert_eq!(
        error.downcast_ref::<io::Error>().map(io::Error::kind),
        Some(io::ErrorKind::AlreadyExists)
    );
    assert_eq!(std::fs::read(path)?, original);
    Ok(())
}

#[test]
fn the_revision_sequence_is_stable_and_every_product_is_first_revision()
-> Result<(), Box<dyn Error>> {
    let mut service = service(DemoExtent::RegionalV2)?;
    service.advance_to(DURATION_NS)?;
    for product in service.store().products() {
        // The bundled demo publishes each product once. When it grows a
        // revising source this assertion is what will notice.
        assert_eq!(
            product.revision.get(),
            1,
            "{} is at revision {}",
            product.product_id,
            product.revision
        );
        assert!(
            product.lifecycle.is_current(),
            "{} is not current",
            product.product_id
        );
    }
    Ok(())
}
