//! Versioned byte-exact transport capture and integrity verification.
//!
//! Format 1 is deliberately a single-record groundwork format. It does not parse
//! waveform samples and is not a decision ledger or external protocol.

mod budget;
mod envelope;
mod error;
mod manifest;
mod storage;

pub use budget::CaptureFormatV1StorageBudget;
pub use envelope::{
    CAPTURE_ENVELOPE_PREFIX_BYTES, CAPTURE_FORMAT_VERSION, MAX_CAPTURE_HEADER_BYTES,
    MAX_CAPTURE_PAYLOAD_BYTES, decode_envelope, encode_envelope,
};
pub use error::{CaptureError, CaptureErrorCategory};
pub use manifest::{
    CaptureReceipt, CaptureWriter, MANIFEST_FORMAT_VERSION, MAX_CAPTURE_MANIFEST_BYTES,
    VerifiedCapture, verify_capture_directory, verify_capture_directory_bounded,
    verify_manifest_bytes, verify_manifest_file,
};
pub use storage::{
    CaptureStorage, CaptureStorageMonitor, CaptureStorageSnapshot, FilesystemCaptureStorage,
    ImmutableObjectWriter,
};
