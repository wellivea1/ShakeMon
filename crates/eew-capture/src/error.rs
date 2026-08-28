use std::{io, path::PathBuf};

use thiserror::Error;

use eew_domain::DomainError;

/// Stable high-level error categories for diagnostics and health output.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CaptureErrorCategory {
    /// Invalid domain identity, timestamp, or record data.
    Validation,
    /// Unsupported envelope or manifest version.
    UnsupportedVersion,
    /// Corrupt, truncated, inconsistent, or hash-mismatched data.
    Integrity,
    /// A repeated record identity under the documented duplicate policy.
    Duplicate,
    /// An incomplete temporary or orphaned finalized object.
    IncompleteWrite,
    /// A filesystem or injected storage failure.
    Storage,
}

impl CaptureErrorCategory {
    /// Returns a stable machine-readable category name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Validation => "validation",
            Self::UnsupportedVersion => "unsupported_version",
            Self::Integrity => "integrity",
            Self::Duplicate => "duplicate",
            Self::IncompleteWrite => "incomplete_write",
            Self::Storage => "storage",
        }
    }
}

/// Typed failures produced by envelope, manifest, and immutable storage handling.
#[derive(Debug, Error)]
pub enum CaptureError {
    /// A dependency-light domain invariant failed.
    #[error(transparent)]
    Domain(#[from] DomainError),

    /// A filesystem operation failed.
    #[error("storage operation `{operation}` failed for `{path}`: {source}")]
    Io {
        /// Stable operation name.
        operation: &'static str,
        /// Affected path.
        path: PathBuf,
        /// Original I/O error.
        #[source]
        source: io::Error,
    },

    /// A deterministic storage failure injected by a test seam.
    #[error("storage operation `{operation}` failed: {message}")]
    StorageFailure {
        /// Stable operation name.
        operation: &'static str,
        /// Non-sensitive failure description.
        message: String,
    },

    /// Immutable finalization found an existing object.
    #[error("immutable capture object already exists: {path}")]
    ImmutableObjectExists {
        /// Existing object path or name.
        path: PathBuf,
    },

    /// The capture magic prefix was invalid.
    #[error("invalid capture-envelope magic")]
    InvalidMagic,

    /// The input was too short or a length field was inconsistent.
    #[error("malformed capture envelope length: {reason}")]
    MalformedLength {
        /// Stable validation reason.
        reason: &'static str,
    },

    /// JSON encoding failed at a trusted writer boundary.
    #[error("could not encode {kind}: {source}")]
    JsonEncode {
        /// Encoded object kind.
        kind: &'static str,
        /// Original serializer error.
        #[source]
        source: serde_json::Error,
    },

    /// JSON parsing failed at an untrusted reader boundary.
    #[error("could not parse {kind}: {source}")]
    JsonParse {
        /// Parsed object kind.
        kind: &'static str,
        /// Original parser error.
        #[source]
        source: serde_json::Error,
    },

    /// Compression or decompression failed at a bounded format-2 boundary.
    #[error("capture compression operation `{operation}` failed")]
    Compression {
        /// Stable operation name; implementation text is retained only as a source.
        operation: &'static str,
        /// Original codec I/O error.
        #[source]
        source: io::Error,
    },

    /// A canonical JSON object was semantically valid but not byte canonical.
    #[error("noncanonical JSON encoding for {kind}")]
    NonCanonicalJson {
        /// Stable object kind.
        kind: &'static str,
    },

    /// A strict format-2 constructor or reader invariant failed.
    #[error("invalid format-2 field `{field}`: {reason}")]
    InvalidFormatV2Field {
        /// Stable field path.
        field: &'static str,
        /// Stable non-sensitive failure reason.
        reason: &'static str,
    },

    /// The reader does not implement this format version.
    #[error("unsupported {kind} version {found}; supported version is {supported}")]
    UnsupportedVersion {
        /// Envelope or manifest.
        kind: &'static str,
        /// Version found in the input.
        found: u16,
        /// Version implemented by this reader.
        supported: u16,
    },

    /// A content hash did not match bytes read back from storage.
    #[error("{object} hash mismatch: expected {expected}, observed {observed}")]
    HashMismatch {
        /// Payload, chunk, manifest field, or record identity.
        object: &'static str,
        /// Expected lower-case SHA-256 value.
        expected: String,
        /// Observed lower-case SHA-256 value.
        observed: String,
    },

    /// An envelope or manifest field disagreed with another authenticated field.
    #[error("capture integrity field `{field}` mismatch: expected {expected}, observed {observed}")]
    FieldMismatch {
        /// Stable field name.
        field: &'static str,
        /// Expected representation.
        expected: String,
        /// Observed representation.
        observed: String,
    },

    /// A file name contained a path separator, parent component, or unexpected name.
    #[error("invalid capture object file name `{name}`")]
    InvalidFileName {
        /// Rejected name.
        name: String,
    },

    /// A caller supplied an unusable directory-verification record bound.
    #[error("capture-directory verification maximum must be at least one record")]
    InvalidVerificationLimit,

    /// A detailed storage-inventory caller supplied a zero object bound.
    #[error("capture-storage inventory maximum must be at least one object")]
    InvalidInventoryLimit,

    /// An exact-object deletion request was empty or exceeded its fixed bound.
    #[error("invalid exact-object deletion request: {reason}")]
    InvalidDeletionRequest {
        /// Stable non-sensitive validation reason.
        reason: &'static str,
    },

    /// A destructive operation encountered an unsafe object topology.
    #[error("exact-object deletion refused unsafe storage topology: {reason}")]
    UnsafeDeletionObject {
        /// Stable non-sensitive topology reason.
        reason: &'static str,
    },

    /// A supposedly deleted registered name was still present afterward.
    #[error("exact-object deletion did not produce observed absence")]
    DeletionObjectStillPresent,

    /// A detailed storage inventory crossed its caller-supplied object bound.
    #[error(
        "capture storage contains at least {observed_at_least} objects; inventory maximum is {maximum}"
    )]
    StorageInventoryLimitExceeded {
        /// Lower bound proven before the scan stopped.
        observed_at_least: usize,
        /// Caller-supplied maximum retained object count.
        maximum: usize,
    },

    /// A capture directory exceeds the caller's bound before payloads are read.
    #[error("capture directory contains {observed} manifests; verification maximum is {maximum}")]
    CaptureDirectoryLimitExceeded {
        /// Exact manifest count observed.
        observed: usize,
        /// Configured maximum manifest count.
        maximum: usize,
    },

    /// A manifest references a chunk that is absent.
    #[error("capture manifest references missing chunk `{file_name}`")]
    MissingChunk {
        /// Referenced chunk file.
        file_name: String,
    },

    /// A record with exactly the same identity was already captured.
    #[error("duplicate transport record identity `{record_id}`")]
    DuplicateRecord {
        /// SHA-256 identity key.
        record_id: String,
    },

    /// The same record identity was observed with different payload bytes.
    #[error(
        "transport record identity `{record_id}` already exists with payload {existing_payload_hash}, not {new_payload_hash}"
    )]
    IdentityConflict {
        /// SHA-256 identity key.
        record_id: String,
        /// Previously committed payload hash.
        existing_payload_hash: String,
        /// New payload hash.
        new_payload_hash: String,
    },

    /// A temporary file indicates interrupted finalization.
    #[error("incomplete capture temporary file `{file_name}`")]
    IncompleteTemporaryWrite {
        /// Temporary file name.
        file_name: String,
    },

    /// A finalized chunk has no referencing manifest.
    #[error("orphan capture chunk `{file_name}` has no manifest")]
    OrphanChunk {
        /// Orphan chunk file name.
        file_name: String,
    },

    /// A capture root contained an entry the flat immutable store cannot account for.
    #[error(
        "unexpected capture-storage entry `{file_name}`; only immediate regular files are allowed"
    )]
    UnexpectedStorageEntry {
        /// Non-sensitive immediate entry name.
        file_name: String,
    },
}

impl CaptureError {
    /// Builds an I/O error without discarding its source.
    #[must_use]
    pub fn io(operation: &'static str, path: impl Into<PathBuf>, source: io::Error) -> Self {
        Self::Io {
            operation,
            path: path.into(),
            source,
        }
    }

    /// Returns a stable diagnostic category.
    #[must_use]
    pub const fn category(&self) -> CaptureErrorCategory {
        match self {
            Self::Domain(_)
            | Self::InvalidFileName { .. }
            | Self::InvalidVerificationLimit
            | Self::InvalidInventoryLimit
            | Self::InvalidDeletionRequest { .. }
            | Self::UnsafeDeletionObject { .. }
            | Self::InvalidFormatV2Field { .. }
            | Self::StorageInventoryLimitExceeded { .. }
            | Self::CaptureDirectoryLimitExceeded { .. } => CaptureErrorCategory::Validation,
            Self::UnsupportedVersion { .. } => CaptureErrorCategory::UnsupportedVersion,
            Self::DuplicateRecord { .. } | Self::IdentityConflict { .. } => {
                CaptureErrorCategory::Duplicate
            }
            Self::IncompleteTemporaryWrite { .. }
            | Self::OrphanChunk { .. }
            | Self::UnexpectedStorageEntry { .. } => CaptureErrorCategory::IncompleteWrite,
            Self::Io { .. } | Self::StorageFailure { .. } | Self::ImmutableObjectExists { .. } => {
                CaptureErrorCategory::Storage
            }
            Self::InvalidMagic
            | Self::MalformedLength { .. }
            | Self::JsonEncode { .. }
            | Self::JsonParse { .. }
            | Self::Compression { .. }
            | Self::NonCanonicalJson { .. }
            | Self::HashMismatch { .. }
            | Self::FieldMismatch { .. }
            | Self::MissingChunk { .. }
            | Self::DeletionObjectStillPresent => CaptureErrorCategory::Integrity,
        }
    }
}
