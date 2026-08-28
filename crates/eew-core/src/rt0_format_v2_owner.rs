//! Activation-bound preparation for the incremental RT0 format-2 owner.
//!
//! Preparation remains pre-contact. The explicit boundary method consumes the
//! prepared value and durably starts the owner ledger, but this module contains
//! no provider, socket, DNS, command, credential, timer, or application path.

use std::sync::Arc;

use eew_capture::{
    CAPTURE_CHUNK_SCHEMA_V2, CAPTURE_COMPRESSION_PROFILE_V2, CAPTURE_ENVELOPE_SCHEMA_V2,
    CAPTURE_MANIFEST_SCHEMA_V2, CAPTURE_READER_SCHEMA_V2, CaptureFormatV2IncrementalOwner,
    CaptureFormatV2OwnerError, CaptureFormatV2OwnerLimits, CaptureFormatV2OwnerRegistration,
    CaptureFormatV2Registration, CaptureFormatV2StagingStorage, CaptureRunExecutionContext,
    CaptureStorage, CaptureStorageInventoryMonitor,
};
use eew_domain::{ContentHash, EndpointId, EvidenceClass, ProviderId};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::{
    ActivationSeedLinkProtocol, ActivationTransportSecurity, PreparedRt0PrecontactAuthority,
};

/// Activation/control binding or generic owner-construction failure.
#[derive(Debug, Error)]
pub enum Rt0FormatV2OwnerError {
    #[error("invalid RT0 format-2 owner field `{field}`: {reason}")]
    InvalidField {
        field: &'static str,
        reason: &'static str,
    },
    #[error(transparent)]
    Owner(#[from] CaptureFormatV2OwnerError),
    #[error("could not encode the registered parser/conformance evidence set")]
    ParserProfileEncoding,
}

/// Pre-contact, activation-bound inputs for one later registered-live owner.
///
/// The type intentionally exposes no transport constructor. The durable owner
/// start name makes duplicate consumption of cloned authority fail no-clobber.
pub struct PreparedRt0FormatV2Owner {
    authority: PreparedRt0PrecontactAuthority,
    raw: Arc<dyn CaptureStorage>,
    monitor: Arc<dyn CaptureStorageInventoryMonitor>,
    staging: Arc<dyn CaptureFormatV2StagingStorage>,
    ledger: Arc<dyn CaptureStorage>,
    limits: CaptureFormatV2OwnerLimits,
    parser_profile_sha256: String,
}

impl PreparedRt0FormatV2Owner {
    #[must_use]
    pub const fn provider_contacted(&self) -> bool {
        false
    }

    #[must_use]
    pub const fn limits(&self) -> CaptureFormatV2OwnerLimits {
        self.limits
    }

    /// Consumes the pre-contact value at the registered-live ownership boundary.
    ///
    /// This writes the immutable owner start and marks the execution context as
    /// registered-live/prospective. A production caller must invoke it only at
    /// the actual provider-contact boundary. No current application calls it,
    /// and this method itself performs no provider operation.
    pub fn begin_registered_live_boundary(
        self,
        started_monotonic_nanos: u64,
    ) -> Result<CaptureFormatV2IncrementalOwner, Rt0FormatV2OwnerError> {
        let activation = self.authority.activation();
        let activation_record = activation.record();
        let context = CaptureRunExecutionContext::registered_live(
            EvidenceClass::Prospective,
            activation.registration_id(),
            activation.canonical_sha256().to_hex(),
        )
        .map_err(|_| Rt0FormatV2OwnerError::InvalidField {
            field: "activation.execution_context",
            reason: "activation identity cannot form a registered-live context",
        })?;
        let endpoint = EndpointId::new(endpoint_identity(activation_record)).map_err(|_| {
            Rt0FormatV2OwnerError::InvalidField {
                field: "activation.feed.endpoint",
                reason: "registered endpoint cannot form a bounded endpoint identity",
            }
        })?;
        let capture = CaptureFormatV2Registration::new(
            activation.registration_id(),
            context,
            ProviderId::new(activation_record.feed.provider_id.clone()).map_err(|_| {
                Rt0FormatV2OwnerError::InvalidField {
                    field: "activation.feed.provider_id",
                    reason: "registered provider identity is invalid",
                }
            })?,
            endpoint,
            activation_record.clock.profile.sha256.clone(),
            self.parser_profile_sha256,
        )
        .map_err(|_| Rt0FormatV2OwnerError::InvalidField {
            field: "activation.capture_registration",
            reason: "activation cannot form a strict format-2 registration",
        })?;
        let owner_registration = CaptureFormatV2OwnerRegistration::new(
            capture,
            Some((
                self.authority
                    .control()
                    .record()
                    .control_registration_id
                    .clone(),
                self.authority.control().canonical_sha256().to_hex(),
            )),
            self.authority.storage_roots().raw(),
            self.authority.storage_roots().ledger(),
            self.limits,
        )?;
        Ok(CaptureFormatV2IncrementalOwner::start(
            owner_registration,
            self.raw,
            self.monitor,
            self.staging,
            self.ledger,
            started_monotonic_nanos,
        )?)
    }
}

/// Cross-checks exact activation formats, finite limits, and storage handles
/// while preserving the pre-contact state.
pub fn prepare_rt0_format_v2_owner(
    authority: PreparedRt0PrecontactAuthority,
    raw: Arc<dyn CaptureStorage>,
    monitor: Arc<dyn CaptureStorageInventoryMonitor>,
    staging: Arc<dyn CaptureFormatV2StagingStorage>,
    ledger: Arc<dyn CaptureStorage>,
) -> Result<PreparedRt0FormatV2Owner, Rt0FormatV2OwnerError> {
    if authority.provider_contacted() {
        return invalid(
            "authority.provider_contacted",
            "owner preparation must remain pre-contact",
        );
    }
    let activation = authority.activation().record();
    for (field, expected, observed) in [
        (
            "formats.capture_envelope_schema",
            CAPTURE_ENVELOPE_SCHEMA_V2,
            activation.formats.capture_envelope_schema.as_str(),
        ),
        (
            "formats.chunk_schema",
            CAPTURE_CHUNK_SCHEMA_V2,
            activation.formats.chunk_schema.as_str(),
        ),
        (
            "formats.manifest_schema",
            CAPTURE_MANIFEST_SCHEMA_V2,
            activation.formats.manifest_schema.as_str(),
        ),
        (
            "formats.compression",
            CAPTURE_COMPRESSION_PROFILE_V2,
            activation.formats.compression.as_str(),
        ),
        (
            "formats.reader_schema",
            CAPTURE_READER_SCHEMA_V2,
            activation.formats.reader_schema.as_str(),
        ),
    ] {
        if expected != observed {
            return invalid(field, "activation selected a different format identity");
        }
    }
    if !activation.formats.compressed_chunks_required
        || activation.feed.credential_permitted
        || activation.feed.failover_permitted
    {
        return invalid(
            "activation.safety",
            "compressed chunks, no credentials, and no failover are required",
        );
    }
    if raw.storage_identity() != Some(authority.storage_roots().raw())
        || staging.staging_storage_identity() != Some(authority.storage_roots().raw())
        || monitor.inventory_storage_identity() != Some(authority.storage_roots().raw())
    {
        return invalid(
            "storage.raw",
            "raw immutable, staging, inventory monitor, and activation identities differ",
        );
    }
    if ledger.storage_identity() != Some(authority.storage_roots().ledger()) {
        return invalid(
            "storage.ledger",
            "owner ledger and activation identities differ",
        );
    }
    let limits = CaptureFormatV2OwnerLimits::new(
        activation.limits.maximum_records,
        activation.limits.maximum_original_payload_bytes,
        activation.limits.maximum_payload_bytes,
        activation.limits.maximum_finalized_bytes,
        activation.limits.maximum_temporary_bytes,
        activation.limits.maximum_file_count,
        activation.limits.maximum_staging_bytes,
        activation.limits.stop_free_bytes,
        activation.limits.reserved_operator_bytes,
        activation.limits.capacity_check_interval_millis,
    )?;
    let parser_profile_bytes =
        serde_json::to_vec(&activation.software.parser_and_conformance_evidence)
            .map_err(|_| Rt0FormatV2OwnerError::ParserProfileEncoding)?;
    let parser_profile_sha256 =
        ContentHash::from_bytes(Sha256::digest(parser_profile_bytes).into()).to_hex();
    Ok(PreparedRt0FormatV2Owner {
        authority,
        raw,
        monitor,
        staging,
        ledger,
        limits,
        parser_profile_sha256,
    })
}

fn endpoint_identity(activation: &crate::RawCaptureActivation) -> String {
    let protocol = match activation.feed.protocol {
        ActivationSeedLinkProtocol::SeedLink31 => "seedlink3",
        ActivationSeedLinkProtocol::SeedLink40 => "seedlink4",
    };
    let security = match activation.feed.transport_security {
        ActivationTransportSecurity::Plaintext => "plaintext",
        ActivationTransportSecurity::Tls => "tls",
    };
    format!(
        "{protocol}+{security}://{}:{}",
        activation.feed.endpoint_host, activation.feed.endpoint_port
    )
}

fn invalid<T>(field: &'static str, reason: &'static str) -> Result<T, Rt0FormatV2OwnerError> {
    Err(Rt0FormatV2OwnerError::InvalidField { field, reason })
}
