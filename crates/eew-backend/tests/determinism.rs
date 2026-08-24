//! The bundled scenario produces the same journal and the same final state
//! every time, and says so in a number.
//!
//! Determinism is claimed all over this project; this is where the demo's copy
//! of the claim is actually checked. Two runs are hashed and compared, and the
//! hashes are pinned to constants — so a change that alters what the demo
//! publishes has to change these lines too, and cannot slip through as
//! "probably fine".
//!
//! The pinned values are not a scientific result. They are a fingerprint of a
//! fixture, and their only job is to make an unintended change loud.

use std::error::Error;

use eew_backend::{BackendService, DURATION_NS};
use eew_protocol::{
    BuildIdentity, Limits, OpaqueId, ProducerIdentity, ProtocolTimestamp, Sha256Hex,
};
use sha2::{Digest, Sha256};

/// The journal hash of a full bundled play-through.
const EXPECTED_JOURNAL_SHA256: &str =
    "b5425530e52a9d4ec5d3ccb97279e02997f67778a119228700902f97adef3c5d";

/// The final-snapshot hash of the same play-through.
const EXPECTED_FINAL_SNAPSHOT_SHA256: &str =
    "0ac0ee1c0b7bafe0eea7082f870ceceae8952935271d346f281745d1c1e1299a";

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
    )?)
}

/// Runs the whole scenario and hashes every delta it produced, in order.
///
/// Hashing the deltas rather than the store is deliberate: the deltas are what
/// a client is told, and two runs that reached the same final state by
/// different routes would be a difference worth catching.
fn play_through() -> Result<(String, String), Box<dyn Error>> {
    let mut service = service()?;
    let mut journal = Sha256::new();
    journal.update(b"eew.bundled-scenario.journal/2\0");

    let mut at = 0_u64;
    while at < DURATION_NS {
        at += 1_000_000_000;
        if let Some(delta) = service.advance_to(at)? {
            journal.update(serde_json::to_vec(&delta)?);
        }
    }

    let mut snapshot = Sha256::new();
    snapshot.update(b"eew.bundled-scenario.final-snapshot/2\0");
    let mut final_state = service.snapshot();
    // The message identity counts messages, so it differs between a run that
    // snapshots once and one that snapshots twice. It is not part of what the
    // state *is*, so it is excluded rather than pinned.
    final_state.message_id = id("message.pinned")?;
    snapshot.update(serde_json::to_vec(&final_state)?);

    Ok((hex(&journal.finalize()), hex(&snapshot.finalize())))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[test]
fn two_runs_of_the_bundled_scenario_agree() -> Result<(), Box<dyn Error>> {
    let first = play_through()?;
    let second = play_through()?;
    assert_eq!(
        first, second,
        "the bundled scenario is not deterministic between runs"
    );
    Ok(())
}

#[test]
fn the_bundled_scenario_matches_its_pinned_hashes() -> Result<(), Box<dyn Error>> {
    let (journal, snapshot) = play_through()?;
    assert_eq!(
        journal, EXPECTED_JOURNAL_SHA256,
        "the demo's journal changed; update EXPECTED_JOURNAL_SHA256 deliberately"
    );
    assert_eq!(
        snapshot, EXPECTED_FINAL_SNAPSHOT_SHA256,
        "the demo's final state changed; update EXPECTED_FINAL_SNAPSHOT_SHA256 deliberately"
    );
    Ok(())
}

#[test]
fn the_revision_sequence_is_stable_and_every_product_is_first_revision()
-> Result<(), Box<dyn Error>> {
    let mut service = service()?;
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
