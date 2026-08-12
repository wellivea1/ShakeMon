use std::{path::Path, sync::Arc};

use eew_capture::{CaptureReceipt, FilesystemCaptureStorage, verify_capture_directory};
use eew_domain::{
    EndpointId, EvidenceClass, ProviderId, RawRecordMetadata, RawTransportRecord, RecordIdentity,
    RecordSequence, SourceIdentity, TransportSessionId,
};
use serde::Serialize;

use crate::{
    Clock, ClockError, GroundworkPipeline, PipelineError, RELEASE_STAGE_ID, ValidatedConfig,
};

/// Stable machine-readable output from the complete synthetic capture path.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct FixtureCaptureResult {
    /// Output schema identifier.
    pub schema_version: &'static str,
    /// Currently authorized release stage.
    pub release_stage: &'static str,
    /// Success state.
    pub status: &'static str,
    /// Explicit evidence boundary.
    pub synthetic: bool,
    /// This groundwork has no warning capability.
    pub warning_capability: bool,
    /// Immutable capture summary.
    pub capture: CaptureReceipt,
    /// Read-back equality for every original fixture byte.
    pub payload_bytes_equal: bool,
}

/// Stable machine-readable output from directory verification.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct FixtureVerificationResult {
    /// Output schema identifier.
    pub schema_version: &'static str,
    /// Currently authorized release stage.
    pub release_stage: &'static str,
    /// Success state.
    pub status: &'static str,
    /// Explicit evidence boundary.
    pub synthetic: bool,
    /// This groundwork has no warning capability.
    pub warning_capability: bool,
    /// Number of manifests with complete integrity verification.
    pub verified_capture_count: usize,
    /// Number whose payload exactly equals the committed synthetic fixture.
    pub fixture_payload_match_count: usize,
    /// Stable verified summaries sorted by record identity.
    pub captures: Vec<CaptureReceipt>,
}

/// Constructs the fixed synthetic record identity using an injected clock.
pub fn build_fixture_record(
    clock: &dyn Clock,
    payload: &[u8],
) -> Result<RawTransportRecord, FixtureError> {
    let reading = clock.now()?;
    let identity = RecordIdentity::new(
        ProviderId::new("synthetic-fixture-provider")?,
        EndpointId::new("fixture://local/transport")?,
        TransportSessionId::new("synthetic-session-0001")?,
        SourceIdentity::new("FDSN:XX_TEST_00_BHZ", "FDSN:XX_TEST_00_BHZ")?,
        RecordSequence::new(1)?,
    );
    let metadata = RawRecordMetadata::new(
        identity,
        reading.utc,
        reading.monotonic,
        EvidenceClass::SyntheticFaultInjection,
    );
    Ok(RawTransportRecord::new(metadata, payload.to_vec())?)
}

/// Runs fixture → bounded channel → chunk → manifest → read-back verification.
pub async fn run_fixture_capture(
    config: &ValidatedConfig,
    clock: &dyn Clock,
    payload: &[u8],
) -> Result<FixtureCaptureResult, FixtureError> {
    let storage = Arc::new(FilesystemCaptureStorage::new(config.capture_directory())?);
    let record = build_fixture_record(clock, payload)?;
    let pipeline = GroundworkPipeline::start(
        storage.clone(),
        config.channel_capacity(),
        config.max_payload_bytes(),
    )?;
    let receipt = pipeline.client().submit(record).await?;
    pipeline.shutdown().await?;
    let verified = verify_capture_directory(storage.as_ref())?;
    let matched = verified.iter().find(|capture| {
        capture.receipt().record_id == receipt.record_id && capture.record().payload() == payload
    });
    if matched.is_none() {
        return Err(FixtureError::VerificationMismatch);
    }
    Ok(FixtureCaptureResult {
        schema_version: "eewctl.fixture.capture/1",
        release_stage: RELEASE_STAGE_ID,
        status: "ok",
        synthetic: true,
        warning_capability: false,
        capture: receipt,
        payload_bytes_equal: true,
    })
}

/// Verifies a capture directory and counts exact fixture-payload matches.
pub fn run_fixture_verify(
    capture_directory: &Path,
    expected_payload: &[u8],
) -> Result<FixtureVerificationResult, FixtureError> {
    let storage = FilesystemCaptureStorage::new(capture_directory)?;
    let verified = verify_capture_directory(&storage)?;
    let fixture_payload_match_count = verified
        .iter()
        .filter(|capture| capture.record().payload() == expected_payload)
        .count();
    let captures: Vec<CaptureReceipt> = verified
        .into_iter()
        .map(|capture| capture.receipt().clone())
        .collect();
    if captures.is_empty() {
        return Err(FixtureError::NoCaptures);
    }
    if fixture_payload_match_count == 0 {
        return Err(FixtureError::FixtureNotFound);
    }
    Ok(FixtureVerificationResult {
        schema_version: "eewctl.fixture.verify/1",
        release_stage: RELEASE_STAGE_ID,
        status: "ok",
        synthetic: true,
        warning_capability: false,
        verified_capture_count: captures.len(),
        fixture_payload_match_count,
        captures,
    })
}

/// Errors specific to construction and end-to-end fixture verification.
#[derive(Debug, thiserror::Error)]
pub enum FixtureError {
    /// Clock acquisition failed.
    #[error(transparent)]
    Clock(#[from] ClockError),
    /// Domain construction failed.
    #[error(transparent)]
    Domain(#[from] eew_domain::DomainError),
    /// Capture storage or integrity failed.
    #[error(transparent)]
    Capture(#[from] eew_capture::CaptureError),
    /// Bounded pipeline submission or shutdown failed.
    #[error(transparent)]
    Pipeline(#[from] PipelineError),
    /// Read-back did not contain byte-identical data for the committed receipt.
    #[error("fixture read-back did not match the committed record and payload bytes")]
    VerificationMismatch,
    /// The requested directory contains no finalized capture manifest.
    #[error("capture directory contains no finalized captures")]
    NoCaptures,
    /// Captures verified structurally, but none contained the committed fixture bytes.
    #[error("no verified capture contains the committed synthetic fixture payload")]
    FixtureNotFound,
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use tempfile::TempDir;

    use eew_domain::{MonotonicTimestamp, ServerReceiptTimestamp, UtcTimestamp};

    use crate::{
        AppConfig, ConfigValidationContext, ManualClock, RELEASE_STAGE_ID, ValidatedConfig,
        run_fixture_capture, run_fixture_verify,
    };

    fn config(directory: &TempDir) -> Result<ValidatedConfig, Box<dyn std::error::Error>> {
        let escaped = directory.path().to_string_lossy().replace('\\', "/");
        let raw: AppConfig = toml::from_str(&format!(
            r#"
                schema_version = 1
                [runtime]
                channel_capacity = 2
                [capture]
                max_payload_bytes = 1024
                [capture.data_directory]
                kind = "absolute"
                path = "{escaped}"
                [provider]
                enabled = false
            "#
        ))?;
        Ok(ValidatedConfig::validate(
            raw,
            &ConfigValidationContext::new(None, PathBuf::from("unused")),
        )?)
    }

    fn clock() -> Result<ManualClock, eew_domain::DomainError> {
        Ok(ManualClock::new(
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_800_000_000_000_000_000)?),
            MonotonicTimestamp::from_nanos(123_456),
        ))
    }

    #[tokio::test]
    async fn complete_fixture_path_is_byte_exact_and_deterministic()
    -> Result<(), Box<dyn std::error::Error>> {
        let first_directory = TempDir::new()?;
        let second_directory = TempDir::new()?;
        let payload = b"EEW\0synthetic\xfffixture\r\n";
        let first = run_fixture_capture(&config(&first_directory)?, &clock()?, payload).await?;
        let second = run_fixture_capture(&config(&second_directory)?, &clock()?, payload).await?;
        assert_eq!(first, second);
        assert_eq!(first.release_stage, RELEASE_STAGE_ID);
        assert!(first.payload_bytes_equal);

        let verified = run_fixture_verify(first_directory.path(), payload)?;
        assert_eq!(verified.verified_capture_count, 1);
        assert_eq!(verified.release_stage, RELEASE_STAGE_ID);
        assert_eq!(verified.fixture_payload_match_count, 1);
        Ok(())
    }
}
