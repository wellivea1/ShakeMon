//! Validated, dependency-light types for the non-scientific groundwork path.
//!
//! This crate deliberately has no filesystem, network, Tokio, logging, provider,
//! or earthquake-science dependencies.

mod error;
mod identity;
mod metadata_time;
mod record;
mod time;
mod version;

pub use error::DomainError;
pub use identity::{
    ContentHash, EndpointId, ProviderId, RecordIdentity, RecordSequence, SourceIdentity,
    TransportSessionId,
};
pub use metadata_time::MetadataEpochTimestamp;
pub use record::{EvidenceClass, RawRecordMetadata, RawTransportRecord};
pub use time::{DataAge, DurationNanos, MonotonicTimestamp, ServerReceiptTimestamp, UtcTimestamp};
pub use version::FormatVersion;
