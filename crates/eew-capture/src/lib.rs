//! Versioned byte-exact transport capture and integrity verification.
//!
//! Format 1 remains the released single-record groundwork format. Format 2 adds
//! bounded multi-record compression and causal operational provenance while
//! retaining strict format-1 readers. Neither format parses waveform samples or
//! acts as a scientific decision ledger or external protocol.

mod acquisition_exposure;
mod budget;
mod envelope;
mod error;
mod format_v2;
mod format_v2_owner;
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
pub use format_v2::{
    CAPTURE_CHUNK_SCHEMA_V2, CAPTURE_COMPRESSION_PROFILE_V2, CAPTURE_ENVELOPE_SCHEMA_V2,
    CAPTURE_FORMAT_V2_CHUNK_PREFIX_BYTES, CAPTURE_FORMAT_V2_VERSION, CAPTURE_MANIFEST_SCHEMA_V2,
    CAPTURE_READER_SCHEMA_V2, CAPTURE_RECEIPT_SCHEMA_V2, CaptureClockObservationV2,
    CaptureClockStateV2, CaptureConnectionObservationV2, CaptureExposureReferenceV2,
    CaptureFormatV2ChunkObjectPlan, CaptureFormatV2ChunkReceipt, CaptureFormatV2Record,
    CaptureFormatV2RecordReceipt, CaptureFormatV2Registration, CaptureFormatV2RunStorageBudget,
    CaptureFormatV2Writer, CaptureGapLossDispositionV2, CaptureParserDispositionV2,
    CaptureResumeDispositionV2, CaptureResumeObservationV2, CaptureSequenceDispositionV2,
    CaptureTransportObservationV2, DecodedCaptureChunkV2, EncodedCaptureFormatV2RecordFrame,
    MAX_CAPTURE_FORMAT_V2_CHUNK_BYTES, MAX_CAPTURE_FORMAT_V2_CHUNK_HEADER_BYTES,
    MAX_CAPTURE_FORMAT_V2_COMPRESSED_BODY_BYTES, MAX_CAPTURE_FORMAT_V2_MANIFEST_BYTES,
    MAX_CAPTURE_FORMAT_V2_ORIGINAL_BYTES_PER_CHUNK, MAX_CAPTURE_FORMAT_V2_PAYLOAD_BYTES,
    MAX_CAPTURE_FORMAT_V2_RECORD_HEADER_BYTES, MAX_CAPTURE_FORMAT_V2_RECORDS_PER_CHUNK,
    MAX_CAPTURE_FORMAT_V2_RUN_ORIGINAL_BYTES, MAX_CAPTURE_FORMAT_V2_RUN_RECORDS,
    MAX_CAPTURE_FORMAT_V2_UNCOMPRESSED_BODY_BYTES, PreparedCaptureChunkV2, VerifiedCaptureChunkV2,
    VerifiedCaptureVersioned, decode_capture_chunk_v2, decode_capture_format_v2_record_frame,
    encode_capture_format_v2_record_frame, prepare_capture_chunk_v2,
    verify_capture_directory_versioned_bounded, verify_capture_manifest_bytes_versioned,
    verify_capture_manifest_file_versioned, verify_capture_manifest_v2_bytes,
    verify_capture_manifest_v2_file,
};
pub use format_v2_owner::{
    CAPTURE_FORMAT_V2_OWNER_CHUNK_COMMIT_SCHEMA, CAPTURE_FORMAT_V2_OWNER_FINAL_SCHEMA,
    CAPTURE_FORMAT_V2_OWNER_INSPECTION_SCHEMA, CAPTURE_FORMAT_V2_OWNER_START_SCHEMA,
    CAPTURE_FORMAT_V2_PROVISIONAL_SCHEMA, CaptureFormatV2AcquisitionCommit,
    CaptureFormatV2AdmissionOutcome, CaptureFormatV2FlushReason, CaptureFormatV2IncrementalOwner,
    CaptureFormatV2OwnerError, CaptureFormatV2OwnerFinalization, CaptureFormatV2OwnerInspection,
    CaptureFormatV2OwnerInspectionStatus, CaptureFormatV2OwnerLedgerReceipt,
    CaptureFormatV2OwnerLimits, CaptureFormatV2OwnerObjectKind, CaptureFormatV2OwnerRegistration,
    CaptureFormatV2ProvisionalInspection, CaptureFormatV2ProvisionalReceipt,
    CaptureFormatV2ProvisionalStatus, CaptureFormatV2StagingAppend, CaptureFormatV2StagingObject,
    CaptureFormatV2StagingStorage, inspect_capture_format_v2_owner,
    inspect_capture_format_v2_provisional_bytes, verify_capture_format_v2_owner_object_bytes,
};
pub use manifest::{
    CaptureFormatV1ObjectPlan, CaptureReceipt, CaptureWriter, MANIFEST_FORMAT_VERSION,
    MAX_CAPTURE_MANIFEST_BYTES, VerifiedCapture, verify_capture_directory,
    verify_capture_directory_bounded, verify_capture_directory_bounded_with_progress,
    verify_capture_directory_count_bounded, verify_capture_directory_count_bounded_with_progress,
    verify_capture_directory_count_concurrent_with_progress, verify_manifest_bytes,
    verify_manifest_file,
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
    CaptureStorage, CaptureStorageDeletion, CaptureStorageDeletionDisposition,
    CaptureStorageDeletionRequest, CaptureStorageEvidence, CaptureStorageExactObjectState,
    CaptureStorageIdentity, CaptureStorageInventory, CaptureStorageInventoryMonitor,
    CaptureStorageInventoryObject, CaptureStorageInventoryObjectKind, CaptureStorageMonitor,
    CaptureStorageSnapshot, FilesystemCaptureStorage, ImmutableObjectWriter,
    MAX_CAPTURE_STORAGE_DELETION_OBJECT_BYTES, capture_temporary_file_belongs_to,
    capture_temporary_file_prefix,
};
