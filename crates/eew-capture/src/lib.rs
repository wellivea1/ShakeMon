//! Versioned byte-exact transport capture and integrity verification.
//!
//! Format 1 is deliberately a single-record groundwork format. It does not parse
//! waveform samples and is not a decision ledger or external protocol.

mod acquisition_exposure;
mod budget;
mod envelope;
mod error;
mod manifest;
mod run_ledger;
mod run_ledger_v2;
mod storage;

pub use acquisition_exposure::{
    ACQUISITION_EXPOSURE_EVENT_SCHEMA, ACQUISITION_EXPOSURE_FINAL_SCHEMA,
    ACQUISITION_EXPOSURE_START_SCHEMA, ACQUISITION_EXPOSURE_VERIFICATION_SCHEMA,
    AcquisitionExposureAuthorization, AcquisitionExposureError, AcquisitionExposureEvent,
    AcquisitionExposureEventReceipt, AcquisitionExposureFrameDisposition,
    AcquisitionExposureLedgerRegistration, AcquisitionExposureLedgerStatus,
    AcquisitionExposureLedgerTermination, AcquisitionExposureLedgerVerificationSummary,
    AcquisitionExposureLedgerWriter, AcquisitionExposureObjectKind,
    AcquisitionExposureReconnectDisposition, AcquisitionExposureRecordReference,
    AcquisitionExposureResumeDisposition, AcquisitionExposureSequenceDisposition,
    AcquisitionExposureShutdownDisposition, AcquisitionExposureStopReason,
    AcquisitionExposureTeeAdmissionReference, AcquisitionExposureTeeResolutionReference,
    AcquisitionExposureTransportFailure, AcquisitionExposureTransportPhase,
    AcquisitionExposureVerifiedEvent, MAX_ACQUISITION_EXPOSURE_EVENTS,
    MAX_ACQUISITION_EXPOSURE_OBJECT_BYTES, MIN_ACQUISITION_EXPOSURE_OBJECT_BYTES,
    VerifiedAcquisitionExposureLedger, recover_acquisition_exposure_ledger,
    verify_acquisition_exposure_ledger, verify_acquisition_exposure_object_bytes,
};
pub use budget::CaptureFormatV1StorageBudget;
pub use envelope::{
    CAPTURE_ENVELOPE_PREFIX_BYTES, CAPTURE_FORMAT_VERSION, MAX_CAPTURE_HEADER_BYTES,
    MAX_CAPTURE_PAYLOAD_BYTES, capture_record_identity_hash, decode_envelope, encode_envelope,
};
pub use error::{CaptureError, CaptureErrorCategory};
pub use manifest::{
    CaptureFormatV1ObjectPlan, CaptureReceipt, CaptureWriter, MANIFEST_FORMAT_VERSION,
    MAX_CAPTURE_MANIFEST_BYTES, VerifiedCapture, verify_capture_directory,
    verify_capture_directory_bounded, verify_manifest_bytes, verify_manifest_file,
};
pub use run_ledger::{
    CAPTURE_RECORD_FINGERPRINT_ALGORITHM, CAPTURE_RUN_LEDGER_ADMISSION_SCHEMA,
    CAPTURE_RUN_LEDGER_CROSS_CHECK_SCHEMA, CAPTURE_RUN_LEDGER_FINAL_SCHEMA,
    CAPTURE_RUN_LEDGER_RESOLUTION_SCHEMA, CAPTURE_RUN_LEDGER_START_SCHEMA,
    CAPTURE_RUN_LEDGER_VERIFICATION_SCHEMA, CaptureReceiptReference, CaptureRecordFingerprint,
    CaptureRunLedgerAdmissionReceipt, CaptureRunLedgerBounds, CaptureRunLedgerCrossCheckSummary,
    CaptureRunLedgerError, CaptureRunLedgerObjectKind, CaptureRunLedgerRegistration,
    CaptureRunLedgerResolutionReceipt, CaptureRunLedgerStatus, CaptureRunLedgerTermination,
    CaptureRunLedgerVerificationSummary, CaptureRunLedgerWriter,
    MAX_CAPTURE_RUN_LEDGER_OBJECT_BYTES, PersistenceCaptureDisposition, PriorityCaptureDisposition,
    VerifiedCaptureRunLedger, fingerprint_capture_record, recover_capture_run_ledger,
    verify_capture_run_ledger, verify_capture_run_ledger_against_capture,
    verify_capture_run_ledger_object_bytes,
};
pub use run_ledger_v2::{
    CAPTURE_RUN_LEDGER_ADMISSION_SCHEMA_V2, CAPTURE_RUN_LEDGER_CROSS_CHECK_SCHEMA_V2,
    CAPTURE_RUN_LEDGER_FINAL_SCHEMA_V2, CAPTURE_RUN_LEDGER_RESOLUTION_SCHEMA_V2,
    CAPTURE_RUN_LEDGER_START_SCHEMA_V2, CAPTURE_RUN_LEDGER_VERIFICATION_SCHEMA_V2,
    CaptureRunExecutionContext, CaptureRunExecutionMode, CaptureRunLedgerCrossCheckSummaryV2,
    CaptureRunLedgerRegistrationV2, CaptureRunLedgerVerificationSummaryV2, CaptureRunLedgerVersion,
    CaptureRunLedgerVersionedObject, CaptureRunLedgerWriterV2, VerifiedCaptureRunLedgerV2,
    VerifiedCaptureRunLedgerVersioned, inspect_capture_run_ledger_against_capture_v2,
    recover_capture_run_ledger_v2, verify_capture_run_ledger_against_capture_v2,
    verify_capture_run_ledger_object_bytes_v2, verify_capture_run_ledger_object_bytes_versioned,
    verify_capture_run_ledger_v2, verify_capture_run_ledger_versioned,
};
pub use storage::{
    CaptureStorage, CaptureStorageIdentity, CaptureStorageInventory,
    CaptureStorageInventoryMonitor, CaptureStorageInventoryObject,
    CaptureStorageInventoryObjectKind, CaptureStorageMonitor, CaptureStorageSnapshot,
    FilesystemCaptureStorage, ImmutableObjectWriter, capture_temporary_file_belongs_to,
    capture_temporary_file_prefix,
};
