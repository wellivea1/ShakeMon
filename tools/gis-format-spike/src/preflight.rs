//! Shared bounded preflight errors and byte helpers.

use sha2::{Digest, Sha256};

/// Stable rejection from a format preflight.
#[derive(Debug, thiserror::Error)]
pub enum PreflightError {
    /// Input exceeded a frozen resource limit.
    #[error("{resource} exceeds limit: observed {observed}, maximum {maximum}")]
    Limit {
        /// Resource name.
        resource: &'static str,
        /// Observed count.
        observed: u64,
        /// Maximum count.
        maximum: u64,
    },
    /// Input is structurally malformed or inconsistent.
    #[error("invalid {field}: {reason}")]
    Invalid {
        /// Field/family name.
        field: &'static str,
        /// Stable reason.
        reason: &'static str,
    },
    /// Bounded decompression failed.
    #[error("decompression failed: {0}")]
    Decompression(String),
    /// I/O failed.
    #[error("I/O failed: {0}")]
    Io(#[from] std::io::Error),
}

/// Lower-case SHA-256 for exact artifact inventories.
#[must_use]
pub fn sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Reads a little-endian `u64` from an exact range.
pub fn u64_le(bytes: &[u8], offset: usize) -> Result<u64, PreflightError> {
    let range = bytes
        .get(offset..offset.saturating_add(8))
        .ok_or(PreflightError::Invalid {
            field: "integer",
            reason: "truncated little-endian u64",
        })?;
    let mut value = [0_u8; 8];
    value.copy_from_slice(range);
    Ok(u64::from_le_bytes(value))
}
