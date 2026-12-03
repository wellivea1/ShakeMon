//! Product-owned daemon seams for the experimental EEW background process.
//!
//! Explicit schema-4 development capture shares the bounded metadata pin and
//! normalization owners exercised by injected fixtures. Registered RT0 and
//! operational qualification retain their separate gates.

pub mod development_capture;
pub mod development_regional;
pub mod development_station;
pub mod live_region;
pub mod live_stationxml;
pub mod recorded_regional;
pub mod regional_policy_publication;
pub mod regional_station;
pub mod rt0_logging;
pub mod source_event;

/// Content identity of the executable producing durable decision revisions.
pub fn current_binary_hash() -> anyhow::Result<eew_domain::ContentHash> {
    use anyhow::Context;
    use sha2::{Digest, Sha256};
    use std::io::Read;
    const MAX_BINARY_BYTES: u64 = 268_435_456;
    let executable = std::env::current_exe().context("locate running lifecycle producer binary")?;
    let mut file = std::fs::File::open(executable)
        .context("open lifecycle producer binary")?
        .take(MAX_BINARY_BYTES + 1);
    let mut digest = Sha256::new();
    let mut count = 0_u64;
    let mut buffer = [0_u8; 65_536];
    loop {
        let read = file
            .read(&mut buffer)
            .context("read lifecycle producer binary")?;
        if read == 0 {
            break;
        }
        count += u64::try_from(read)?;
        anyhow::ensure!(
            count <= MAX_BINARY_BYTES,
            "lifecycle producer binary exceeds its hash bound"
        );
        digest.update(&buffer[..read]);
    }
    Ok(eew_domain::ContentHash::from_bytes(
        digest.finalize().into(),
    ))
}
