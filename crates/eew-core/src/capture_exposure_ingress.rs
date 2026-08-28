//! Local injected composition of a claim-aware reserved capture tee and the
//! bounded acquisition-exposure ledger.
//!
//! The component deliberately has no transport, reconnect, application,
//! metadata, scientific, or warning wiring. It proves that every record the
//! local owner accepts is durably received, classified, admitted or excluded,
//! resolved in order, and cross-checked before normal finalization.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use eew_capture::{
    AcquisitionExposureAuthorization, AcquisitionExposureError, AcquisitionExposureEvent,
    AcquisitionExposureEventReceipt, AcquisitionExposureFrameDisposition,
    AcquisitionExposureLedgerRegistration, AcquisitionExposureLedgerVerificationSummary,
    AcquisitionExposureLedgerWriter, AcquisitionExposureReconnectDisposition,
    AcquisitionExposureRecordReference, AcquisitionExposureResumeDisposition,
    AcquisitionExposureSequenceDisposition, AcquisitionExposureShutdownDisposition,
    AcquisitionExposureStopReason, AcquisitionExposureTeeAdmissionReference,
    AcquisitionExposureTeeResolutionReference, AcquisitionExposureTransportFailure,
    AcquisitionExposureTransportPhase, CaptureReceiptReference, CaptureRunExecutionContext,
    CaptureRunExecutionMode, CaptureRunLedgerRegistrationV2, CaptureRunLedgerResolutionReceipt,
    CaptureStorage, CaptureStorageIdentity, CaptureStorageInventoryMonitor,
    PersistenceCaptureDisposition, PriorityCaptureDisposition, VerifiedAcquisitionExposureLedger,
    VerifiedCaptureRunLedgerV2, recover_acquisition_exposure_ledger,
    verify_acquisition_exposure_ledger, verify_capture_run_ledger_v2,
};
use eew_domain::{EvidenceClass, RawTransportRecord};
use serde::Serialize;
use thiserror::Error;

use crate::{
    PriorityCaptureVerifier, ReservedCaptureAuthorization, ReservedCaptureTeeAdmissionV2,
    ReservedCaptureTeeError, ReservedCaptureTeeIngress, ReservedCaptureTeeResolutionV2,
    ReservedCaptureTeeShutdownV2, ValidatedCaptureRunPolicy,
};

pub const EXPOSURE_TRACKED_CAPTURE_ADMISSION_SCHEMA: &str =
    "eew.capture-tee.exposure-tracked-admission/1";
pub const EXPOSURE_TRACKED_CAPTURE_RESOLUTION_SCHEMA: &str =
    "eew.capture-tee.exposure-tracked-resolution/1";
pub const EXPOSURE_TRACKED_CAPTURE_SHUTDOWN_SCHEMA: &str =
    "eew.capture-tee.exposure-tracked-shutdown/1";

const QUALIFICATION: &str = "local injected claim-aware capture/exposure composition evidence; not provider, complete-exposure, scientific, warning, latency, or operational qualification";
const EVENTS_PER_REGISTERED_RECORD: u64 = 5;
const FIXED_EVENT_MARGIN: u64 = 8;
// Before another complete frame is obtained, retain room for its received,
// sequence, and admission path; all pending ordered resolutions; the first
// loss stop/invalidation pair; and requested/drained/final shutdown.
const NEXT_FRAME_EVENT_RESERVE_BASE: u64 = 9;

/// Minimum event budget that can account for every registered record and closure.
#[must_use]
pub const fn minimum_acquisition_exposure_events(maximum_records: u64) -> Option<u64> {
    match maximum_records.checked_mul(EVENTS_PER_REGISTERED_RECORD) {
        Some(record_events) => record_events.checked_add(FIXED_EVENT_MARGIN),
        None => None,
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "disposition", rename_all = "snake_case")]
pub enum ExposureTrackedCaptureAdmission {
    Admitted {
        schema_version: &'static str,
        tee: Box<ReservedCaptureTeeAdmissionV2>,
        received_event: AcquisitionExposureEventReceipt,
        sequence_event: AcquisitionExposureEventReceipt,
        admission_event: AcquisitionExposureEventReceipt,
        all_observed_boundaries_accounted: bool,
        complete_exposure: bool,
        provider_contacted: bool,
        scientific_processing: bool,
        warning_capability: bool,
        qualification: &'static str,
    },
    Excluded {
        schema_version: &'static str,
        frame_disposition: AcquisitionExposureFrameDisposition,
        received_event: AcquisitionExposureEventReceipt,
        sequence_event: AcquisitionExposureEventReceipt,
        terminal_event: AcquisitionExposureEventReceipt,
        /// Internal durable receipt used by the Package-C owner. Omitting it
        /// preserves the released admission-schema-1 serialized shape.
        #[serde(skip_serializing)]
        continuity_event: Option<AcquisitionExposureEventReceipt>,
        all_observed_boundaries_accounted: bool,
        complete_exposure: bool,
        provider_contacted: bool,
        scientific_processing: bool,
        warning_capability: bool,
        qualification: &'static str,
    },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ExposureTrackedCaptureResolution {
    pub schema_version: &'static str,
    pub tee: ReservedCaptureTeeResolutionV2,
    pub exposure_event: AcquisitionExposureEventReceipt,
    pub continuity_event: Option<AcquisitionExposureEventReceipt>,
    pub all_observed_boundaries_accounted: bool,
    pub complete_exposure: bool,
    pub provider_contacted: bool,
    pub scientific_processing: bool,
    pub warning_capability: bool,
    pub qualification: &'static str,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ExposureTrackedCaptureShutdown {
    pub schema_version: &'static str,
    pub execution_mode: CaptureRunExecutionMode,
    pub evidence_class: EvidenceClass,
    pub admitted_records: u64,
    pub resolved_records: u64,
    pub terminal_pre_admission_records: u64,
    pub tee: ReservedCaptureTeeShutdownV2,
    pub exposure: AcquisitionExposureLedgerVerificationSummary,
    pub all_observed_boundaries_accounted: bool,
    pub complete_exposure: bool,
    pub provider_contacted: bool,
    pub scientific_processing: bool,
    pub warning_capability: bool,
    pub throughput_improvement: bool,
    pub latency_improvement: bool,
    pub experimental: bool,
    pub qualification: &'static str,
}

#[derive(Clone)]
struct SeenRecord {
    payload_sha256: String,
    received_event_ordinal: u64,
}

#[derive(Clone, Copy)]
struct PendingExposure {
    admission_event_ordinal: u64,
    sequence: AcquisitionExposureSequenceDisposition,
}

/// Immutable registrations and finite limits for one local composition.
pub struct ExposureTrackedCaptureConfiguration {
    tee_registration: CaptureRunLedgerRegistrationV2,
    exposure_registration: AcquisitionExposureLedgerRegistration,
    policy: ValidatedCaptureRunPolicy,
    maximum_payload_bytes: usize,
}

impl ExposureTrackedCaptureConfiguration {
    #[must_use]
    pub const fn new(
        tee_registration: CaptureRunLedgerRegistrationV2,
        exposure_registration: AcquisitionExposureLedgerRegistration,
        policy: ValidatedCaptureRunPolicy,
        maximum_payload_bytes: usize,
    ) -> Self {
        Self {
            tee_registration,
            exposure_registration,
            policy,
            maximum_payload_bytes,
        }
    }
}

/// Single local owner for exposure writing and claim-aware reserved capture.
pub struct ExposureTrackedCaptureTeeIngress {
    context: CaptureRunExecutionContext,
    tee: Option<ReservedCaptureTeeIngress>,
    exposure: AcquisitionExposureLedgerWriter,
    tee_ledger_storage: Arc<dyn CaptureStorage>,
    exposure_storage: Arc<dyn CaptureStorage>,
    maximum_records: u64,
    exposure_maximum_events: u64,
    exposure_maximum_object_bytes: usize,
    identity_registry: BTreeMap<String, SeenRecord>,
    maximum_identity_records: usize,
    pending: BTreeMap<u64, PendingExposure>,
    resolution_authorizations: BTreeMap<u64, AcquisitionExposureAuthorization>,
    continuity_generation: u64,
    continuity_stop_recorded: bool,
    last_durable_record_id: Option<String>,
    stopped: bool,
    recovery_required: bool,
}

impl ExposureTrackedCaptureTeeIngress {
    /// Starts three pairwise identity-distinct, empty dedicated roots under one
    /// injected execution context.
    pub fn start<S>(
        capture_storage: Arc<S>,
        tee_ledger_storage: Arc<dyn CaptureStorage>,
        exposure_storage: Arc<dyn CaptureStorage>,
        verifier: Arc<dyn PriorityCaptureVerifier>,
        configuration: ExposureTrackedCaptureConfiguration,
    ) -> Result<Self, ExposureTrackedCaptureError>
    where
        S: CaptureStorage + CaptureStorageInventoryMonitor + 'static,
    {
        let ExposureTrackedCaptureConfiguration {
            tee_registration,
            exposure_registration,
            policy,
            maximum_payload_bytes,
        } = configuration;
        let context = tee_registration.execution_context().clone();
        if context.mode() != CaptureRunExecutionMode::InjectedLocalFixture
            || context.provider_contacted()
        {
            return Err(ExposureTrackedCaptureError::RegisteredLiveUnavailable);
        }
        if exposure_registration.run_id() != tee_registration.run_id()
            || exposure_registration.execution_context() != &context
        {
            return Err(ExposureTrackedCaptureError::RegistrationMismatch);
        }
        let maximum_events_required =
            minimum_acquisition_exposure_events(tee_registration.bounds().max_records())
                .ok_or(ExposureTrackedCaptureError::AccountingOverflow)?;
        if exposure_registration.maximum_events() < maximum_events_required {
            return Err(ExposureTrackedCaptureError::ExposureEventBudget {
                observed: exposure_registration.maximum_events(),
                required: maximum_events_required,
            });
        }
        let raw_identity = CaptureStorage::storage_identity(capture_storage.as_ref()).ok_or(
            ExposureTrackedCaptureError::StorageIdentityUnavailable {
                root: "raw_capture",
            },
        )?;
        let tee_identity = tee_ledger_storage.storage_identity().ok_or(
            ExposureTrackedCaptureError::StorageIdentityUnavailable {
                root: "capture_tee_ledger",
            },
        )?;
        let exposure_identity = exposure_storage.storage_identity().ok_or(
            ExposureTrackedCaptureError::StorageIdentityUnavailable {
                root: "acquisition_exposure_ledger",
            },
        )?;
        require_distinct_identities(raw_identity, tee_identity, exposure_identity)?;
        require_empty_root("raw_capture", capture_storage.as_ref())?;
        require_empty_root("capture_tee_ledger", tee_ledger_storage.as_ref())?;
        require_empty_root("acquisition_exposure_ledger", exposure_storage.as_ref())?;
        let exposure_maximum_events = exposure_registration.maximum_events();
        let exposure_maximum_object_bytes = exposure_registration.maximum_object_bytes();
        let maximum_records = tee_registration.bounds().max_records();
        let exposure = AcquisitionExposureLedgerWriter::start(
            exposure_storage.clone(),
            exposure_registration,
        )?;
        let maximum_identity_records = usize::try_from(
            tee_registration
                .bounds()
                .max_records()
                .checked_add(1)
                .ok_or(ExposureTrackedCaptureError::AccountingOverflow)?,
        )
        .map_err(|_| ExposureTrackedCaptureError::AccountingOverflow)?;
        let tee = ReservedCaptureTeeIngress::start_v2(
            capture_storage,
            tee_ledger_storage.clone(),
            tee_registration,
            verifier,
            policy,
            maximum_payload_bytes,
        )?;
        Ok(Self {
            context,
            tee: Some(tee),
            exposure,
            tee_ledger_storage,
            exposure_storage,
            maximum_records,
            exposure_maximum_events,
            exposure_maximum_object_bytes,
            identity_registry: BTreeMap::new(),
            maximum_identity_records,
            pending: BTreeMap::new(),
            resolution_authorizations: BTreeMap::new(),
            continuity_generation: 0,
            continuity_stop_recorded: false,
            last_durable_record_id: None,
            stopped: false,
            recovery_required: false,
        })
    }

    #[must_use]
    pub fn accepting_records(&self) -> bool {
        let event_capacity_available = u64::try_from(self.pending.len())
            .ok()
            .and_then(|pending| pending.checked_mul(2))
            .and_then(|pending_events| pending_events.checked_add(NEXT_FRAME_EVENT_RESERVE_BASE))
            .is_some_and(|required| self.exposure.remaining_event_capacity() >= required);
        !self.stopped
            && event_capacity_available
            && self
                .tee
                .as_ref()
                .is_some_and(ReservedCaptureTeeIngress::accepting_records)
    }

    pub(crate) const fn execution_context(&self) -> &CaptureRunExecutionContext {
        &self.context
    }

    pub(crate) const fn maximum_records(&self) -> u64 {
        self.maximum_records
    }

    pub(crate) fn pending_count(&self) -> usize {
        self.pending.len()
    }

    pub(crate) const fn continuity_generation(&self) -> u64 {
        self.continuity_generation
    }

    pub(crate) fn remaining_exposure_events(&self) -> u64 {
        self.exposure.remaining_event_capacity()
    }

    pub(crate) fn record_connection_attempt(
        &mut self,
        attempt_ordinal: u32,
        resume_cursor_sha256: Option<String>,
    ) -> Result<AcquisitionExposureEventReceipt, ExposureTrackedCaptureError> {
        self.append_exposure(AcquisitionExposureEvent::ConnectionAttempt {
            attempt_ordinal,
            resume_cursor_sha256,
        })
    }

    pub(crate) fn record_negotiated_session(
        &mut self,
        session_id_sha256: String,
    ) -> Result<AcquisitionExposureEventReceipt, ExposureTrackedCaptureError> {
        self.append_exposure(AcquisitionExposureEvent::NegotiatedSession { session_id_sha256 })
    }

    pub(crate) fn record_transport_failure(
        &mut self,
        phase: AcquisitionExposureTransportPhase,
        category: AcquisitionExposureTransportFailure,
    ) -> Result<AcquisitionExposureEventReceipt, ExposureTrackedCaptureError> {
        self.append_exposure(AcquisitionExposureEvent::TransportFailure { phase, category })
    }

    pub(crate) fn record_reconnect(
        &mut self,
        disposition: AcquisitionExposureReconnectDisposition,
        attempt_ordinal: u32,
        delay_millis: Option<u64>,
        resume_cursor_sha256: Option<String>,
    ) -> Result<AcquisitionExposureEventReceipt, ExposureTrackedCaptureError> {
        self.append_exposure(AcquisitionExposureEvent::Reconnect {
            disposition,
            attempt_ordinal,
            delay_millis,
            resume_cursor_sha256,
        })
    }

    pub(crate) fn record_resume(
        &mut self,
        disposition: AcquisitionExposureResumeDisposition,
        cursor_sha256: Option<String>,
        related_event_ordinal: Option<u64>,
    ) -> Result<AcquisitionExposureEventReceipt, ExposureTrackedCaptureError> {
        self.append_exposure(AcquisitionExposureEvent::Resume {
            disposition,
            cursor_sha256,
            related_event_ordinal,
        })
    }

    pub(crate) fn record_owner_stop(
        &mut self,
        reason: AcquisitionExposureStopReason,
        received_event_ordinal: Option<u64>,
    ) -> Result<AcquisitionExposureEventReceipt, ExposureTrackedCaptureError> {
        let receipt = self.append_exposure(AcquisitionExposureEvent::IntakeStopped {
            reason,
            received_event_ordinal,
        })?;
        self.stopped = true;
        Ok(receipt)
    }

    pub(crate) fn record_complete_frame_terminal(
        &mut self,
        record: &RawTransportRecord,
        sequence: AcquisitionExposureSequenceDisposition,
        disposition: AcquisitionExposureFrameDisposition,
        related_event_ordinal: Option<u64>,
    ) -> Result<ExposureTrackedCaptureAdmission, ExposureTrackedCaptureError> {
        if self.stopped {
            return Err(ExposureTrackedCaptureError::IntakeStopped);
        }
        if !matches!(
            disposition,
            AcquisitionExposureFrameDisposition::FramingRejected
                | AcquisitionExposureFrameDisposition::VersionRejected
                | AcquisitionExposureFrameDisposition::LengthRejected
                | AcquisitionExposureFrameDisposition::IdentityRejected
                | AcquisitionExposureFrameDisposition::BoundRejected
                | AcquisitionExposureFrameDisposition::DuplicateIdentical
                | AcquisitionExposureFrameDisposition::DuplicateConflicting
                | AcquisitionExposureFrameDisposition::ReorderedOverlap
        ) {
            return Err(ExposureTrackedCaptureError::InvalidOwnerTerminalDisposition);
        }
        let relation_required = matches!(
            disposition,
            AcquisitionExposureFrameDisposition::DuplicateIdentical
                | AcquisitionExposureFrameDisposition::DuplicateConflicting
                | AcquisitionExposureFrameDisposition::ReorderedOverlap
        );
        if relation_required != related_event_ordinal.is_some() {
            return Err(ExposureTrackedCaptureError::InvalidOwnerTerminalRelation);
        }
        if record.metadata().evidence_class() != self.context.evidence_class() {
            return Err(ExposureTrackedCaptureError::ContextMismatch);
        }
        let received_event = self.append_exposure(AcquisitionExposureEvent::FrameReceived {
            record: AcquisitionExposureRecordReference::from_record(record)?,
        })?;
        let sequence_event =
            self.append_exposure(AcquisitionExposureEvent::SequenceClassified {
                received_event_ordinal: received_event.event_ordinal,
                disposition: sequence,
            })?;
        let terminal_event = self.append_exposure(AcquisitionExposureEvent::FrameTerminal {
            received_event_ordinal: received_event.event_ordinal,
            disposition,
            related_event_ordinal,
        })?;
        let continuity_event =
            if disposition == AcquisitionExposureFrameDisposition::DuplicateConflicting {
                self.append_exposure(AcquisitionExposureEvent::IntakeStopped {
                    reason: AcquisitionExposureStopReason::DuplicateConflict,
                    received_event_ordinal: None,
                })?;
                self.stopped = true;
                let continuity_event = self.invalidate_continuity(terminal_event.event_ordinal)?;
                self.continuity_stop_recorded = true;
                Some(continuity_event)
            } else {
                None
            };
        Ok(ExposureTrackedCaptureAdmission::Excluded {
            schema_version: EXPOSURE_TRACKED_CAPTURE_ADMISSION_SCHEMA,
            frame_disposition: disposition,
            received_event,
            sequence_event,
            terminal_event,
            continuity_event,
            all_observed_boundaries_accounted: false,
            complete_exposure: false,
            provider_contacted: false,
            scientific_processing: false,
            warning_capability: false,
            qualification: QUALIFICATION,
        })
    }

    /// Durably records one complete local fixture frame, its supplied sequence
    /// classification, and exactly one admission or pre-admission disposition.
    ///
    /// The single acquisition owner must call [`Self::accepting_records`] before
    /// obtaining the next fixture frame. That check reserves enough exposure
    /// events to account for the frame, every pending resolution, the first
    /// continuity loss, and normal shutdown.
    pub async fn submit(
        &mut self,
        record: RawTransportRecord,
        caller_token: u64,
        sequence: AcquisitionExposureSequenceDisposition,
    ) -> Result<ExposureTrackedCaptureAdmission, ExposureTrackedCaptureError> {
        if self.stopped || !self.accepting_records() {
            return Err(ExposureTrackedCaptureError::IntakeStopped);
        }
        if record.metadata().evidence_class() != self.context.evidence_class() {
            return Err(ExposureTrackedCaptureError::ContextMismatch);
        }
        let record_reference = AcquisitionExposureRecordReference::from_record(&record)?;
        let received_event = self.append_exposure(AcquisitionExposureEvent::FrameReceived {
            record: record_reference.clone(),
        })?;
        let sequence_event =
            self.append_exposure(AcquisitionExposureEvent::SequenceClassified {
                received_event_ordinal: received_event.event_ordinal,
                disposition: sequence,
            })?;
        if let Some(seen) = self
            .identity_registry
            .get(&record_reference.record_id)
            .cloned()
        {
            let disposition = if seen.payload_sha256 == record_reference.payload_sha256 {
                AcquisitionExposureFrameDisposition::DuplicateIdentical
            } else {
                AcquisitionExposureFrameDisposition::DuplicateConflicting
            };
            let terminal_event = self.append_exposure(AcquisitionExposureEvent::FrameTerminal {
                received_event_ordinal: received_event.event_ordinal,
                disposition,
                related_event_ordinal: Some(seen.received_event_ordinal),
            })?;
            let continuity_event = if disposition
                == AcquisitionExposureFrameDisposition::DuplicateConflicting
            {
                self.stopped = true;
                self.append_exposure(AcquisitionExposureEvent::IntakeStopped {
                    reason: AcquisitionExposureStopReason::DuplicateConflict,
                    received_event_ordinal: None,
                })?;
                let continuity_event = self.invalidate_continuity(terminal_event.event_ordinal)?;
                self.continuity_stop_recorded = true;
                Some(continuity_event)
            } else {
                None
            };
            return Ok(ExposureTrackedCaptureAdmission::Excluded {
                schema_version: EXPOSURE_TRACKED_CAPTURE_ADMISSION_SCHEMA,
                frame_disposition: disposition,
                received_event,
                sequence_event,
                terminal_event,
                continuity_event,
                all_observed_boundaries_accounted: false,
                complete_exposure: false,
                provider_contacted: false,
                scientific_processing: false,
                warning_capability: false,
                qualification: QUALIFICATION,
            });
        }
        if self.identity_registry.len() >= self.maximum_identity_records {
            self.stopped = true;
            self.append_exposure(AcquisitionExposureEvent::IntakeStopped {
                reason: AcquisitionExposureStopReason::RecordLimit,
                received_event_ordinal: Some(received_event.event_ordinal),
            })?;
            let terminal_event = self.append_exposure(AcquisitionExposureEvent::FrameTerminal {
                received_event_ordinal: received_event.event_ordinal,
                disposition: AcquisitionExposureFrameDisposition::ExcludedAfterCapacityStop,
                related_event_ordinal: None,
            })?;
            return Ok(ExposureTrackedCaptureAdmission::Excluded {
                schema_version: EXPOSURE_TRACKED_CAPTURE_ADMISSION_SCHEMA,
                frame_disposition: AcquisitionExposureFrameDisposition::ExcludedAfterCapacityStop,
                received_event,
                sequence_event,
                terminal_event,
                continuity_event: None,
                all_observed_boundaries_accounted: false,
                complete_exposure: false,
                provider_contacted: false,
                scientific_processing: false,
                warning_capability: false,
                qualification: QUALIFICATION,
            });
        }
        self.identity_registry.insert(
            record_reference.record_id.clone(),
            SeenRecord {
                payload_sha256: record_reference.payload_sha256.clone(),
                received_event_ordinal: received_event.event_ordinal,
            },
        );
        let tee = match self
            .tee
            .as_mut()
            .ok_or(ExposureTrackedCaptureError::TeeMissing)?
            .submit_v2(record, caller_token)
            .await
        {
            Ok(tee) => tee,
            Err(source) => {
                if let Some((disposition, stop_reason)) = classify_pre_admission_refusal(&source) {
                    if let Some(reason) = stop_reason {
                        self.stopped = true;
                        self.append_exposure(AcquisitionExposureEvent::IntakeStopped {
                            reason,
                            received_event_ordinal: Some(received_event.event_ordinal),
                        })?;
                    }
                    let terminal_event =
                        self.append_exposure(AcquisitionExposureEvent::FrameTerminal {
                            received_event_ordinal: received_event.event_ordinal,
                            disposition,
                            related_event_ordinal: None,
                        })?;
                    return Ok(ExposureTrackedCaptureAdmission::Excluded {
                        schema_version: EXPOSURE_TRACKED_CAPTURE_ADMISSION_SCHEMA,
                        frame_disposition: disposition,
                        received_event,
                        sequence_event,
                        terminal_event,
                        continuity_event: None,
                        all_observed_boundaries_accounted: false,
                        complete_exposure: false,
                        provider_contacted: false,
                        scientific_processing: false,
                        warning_capability: false,
                        qualification: QUALIFICATION,
                    });
                }
                self.stopped = true;
                self.append_exposure(AcquisitionExposureEvent::IntakeStopped {
                    reason: AcquisitionExposureStopReason::AdmissionFailure,
                    received_event_ordinal: Some(received_event.event_ordinal),
                })?;
                return Err(ExposureTrackedCaptureError::Tee(source));
            }
        };
        let admission_reference = AcquisitionExposureTeeAdmissionReference {
            ingress_ordinal: tee.ingress_ordinal,
            admission_file: tee.tee.admission_file.clone(),
            admission_sha256: tee.tee.admission_sha256.clone(),
            fingerprint: tee.tee.fingerprint.clone(),
        };
        let admission_event = self.append_exposure(AcquisitionExposureEvent::TeeAdmission {
            received_event_ordinal: received_event.event_ordinal,
            admission: admission_reference,
        })?;
        if self
            .pending
            .insert(
                tee.ingress_ordinal,
                PendingExposure {
                    admission_event_ordinal: admission_event.event_ordinal,
                    sequence,
                },
            )
            .is_some()
        {
            self.stopped = true;
            self.recovery_required = true;
            return Err(ExposureTrackedCaptureError::PendingDuplicate {
                ingress_ordinal: tee.ingress_ordinal,
            });
        }
        Ok(ExposureTrackedCaptureAdmission::Admitted {
            schema_version: EXPOSURE_TRACKED_CAPTURE_ADMISSION_SCHEMA,
            tee: Box::new(tee),
            received_event,
            sequence_event,
            admission_event,
            all_observed_boundaries_accounted: false,
            complete_exposure: false,
            provider_contacted: false,
            scientific_processing: false,
            warning_capability: false,
            qualification: QUALIFICATION,
        })
    }

    /// Records the next contiguous tee resolution before exposing it to the
    /// local acquisition owner.
    pub async fn next_resolution(
        &mut self,
    ) -> Result<Option<ExposureTrackedCaptureResolution>, ExposureTrackedCaptureError> {
        let resolution = match self
            .tee
            .as_mut()
            .ok_or(ExposureTrackedCaptureError::TeeMissing)?
            .next_resolution_v2()
            .await
        {
            Ok(value) => value,
            Err(source) => {
                self.stopped = true;
                self.recovery_required = true;
                return Err(ExposureTrackedCaptureError::Tee(source));
            }
        };
        resolution
            .map(|value| self.record_resolution(value))
            .transpose()
    }

    /// Normal shutdown records request, drains and exposure-resolves all tee
    /// work, verifies both ledgers/raw capture, then writes drained/final events.
    pub async fn shutdown(
        mut self,
    ) -> Result<ExposureTrackedCaptureShutdown, ExposureTrackedCaptureError> {
        self.stopped = true;
        let recovery_required_before_shutdown = self.recovery_required;
        let request_error = if recovery_required_before_shutdown {
            None
        } else {
            self.append_exposure(AcquisitionExposureEvent::Shutdown {
                disposition: AcquisitionExposureShutdownDisposition::Requested,
            })
            .err()
        };
        let tee = self
            .tee
            .take()
            .ok_or(ExposureTrackedCaptureError::TeeMissing)?;
        let tee_shutdown = match tee.shutdown_v2().await {
            Ok(value) => value,
            Err(source) => {
                self.attempt_storage_recovery();
                return Err(ExposureTrackedCaptureError::Tee(source));
            }
        };
        if recovery_required_before_shutdown {
            self.attempt_storage_recovery();
            return Err(ExposureTrackedCaptureError::RecoveryRequiredBoundary);
        }
        if let Some(error) = request_error {
            self.attempt_storage_recovery();
            return Err(error);
        }
        for resolution in tee_shutdown.shutdown_resolutions.clone() {
            if let Err(error) = self.record_resolution(resolution) {
                self.attempt_storage_recovery();
                return Err(error);
            }
        }
        if !self.pending.is_empty() {
            self.attempt_storage_recovery();
            return Err(ExposureTrackedCaptureError::PendingAtShutdown {
                observed: self.pending.len(),
            });
        }
        if let Err(error) = self.append_exposure(AcquisitionExposureEvent::Shutdown {
            disposition: AcquisitionExposureShutdownDisposition::Drained,
        }) {
            self.attempt_storage_recovery();
            return Err(error);
        }
        if let Err(error) = self.append_exposure(AcquisitionExposureEvent::Shutdown {
            disposition: AcquisitionExposureShutdownDisposition::Final,
        }) {
            self.attempt_storage_recovery();
            return Err(error);
        }
        let exposure_summary = match self.exposure.finalize_normal() {
            Ok(summary) => summary,
            Err(source) => {
                self.attempt_storage_recovery();
                return Err(ExposureTrackedCaptureError::Exposure(source));
            }
        };
        let verified = verify_acquisition_exposure_ledger(
            self.exposure_storage.as_ref(),
            self.exposure_maximum_events,
            self.exposure_maximum_object_bytes,
        )?;
        let verified_tee =
            verify_capture_run_ledger_v2(self.tee_ledger_storage.as_ref(), self.maximum_records)?;
        if verified.summary() != &exposure_summary
            || !cross_check_exposure_and_tee(
                &verified,
                &verified_tee,
                &self.resolution_authorizations,
            )
            || exposure_summary.execution_mode != self.context.mode()
            || exposure_summary.evidence_class != self.context.evidence_class()
            || exposure_summary.activation_registration_id.as_deref()
                != self.context.activation_registration_id()
            || exposure_summary.activation_registration_sha256.as_deref()
                != self.context.activation_registration_sha256()
            || exposure_summary.provider_contacted
            || !exposure_summary.all_observed_boundaries_accounted
            || exposure_summary.complete_exposure
            || !exposure_summary.experimental
            || exposure_summary.scientific_processing
            || exposure_summary.warning_capability
            || tee_shutdown.execution_mode != self.context.mode()
            || tee_shutdown.evidence_class != self.context.evidence_class()
            || tee_shutdown.activation_registration_id.as_deref()
                != self.context.activation_registration_id()
            || tee_shutdown.activation_registration_sha256.as_deref()
                != self.context.activation_registration_sha256()
            || tee_shutdown.provider_contacted
            || tee_shutdown.complete_exposure
            || tee_shutdown.scientific_processing
            || tee_shutdown.warning_capability
            || tee_shutdown.throughput_improvement
            || tee_shutdown.latency_improvement
            || !tee_shutdown.experimental
            || tee_shutdown.all_observed_boundaries_accounted
            || !tee_shutdown.normal_final_verified
            || !tee_shutdown.capture_cross_check_passed
            || exposure_summary.tee_admission_count != tee_shutdown.admitted_records
            || exposure_summary.tee_resolution_count != tee_shutdown.resolved_records
            || exposure_summary.acquisition_committed_count
                != tee_shutdown.acquisition_committed_records
            || exposure_summary.branch_loss_count != tee_shutdown.branch_loss_records
            || exposure_summary.withheld_count
                != tee_shutdown
                    .withheld_after_prior_loss_records
                    .checked_add(tee_shutdown.storage_integrity_withheld_records)
                    .ok_or(ExposureTrackedCaptureError::AccountingOverflow)?
            || exposure_summary.caller_cancelled_count
                != tee_shutdown.caller_cancelled_after_admission_records
        {
            return Err(ExposureTrackedCaptureError::FinalCrossCheckMismatch);
        }
        Ok(ExposureTrackedCaptureShutdown {
            schema_version: EXPOSURE_TRACKED_CAPTURE_SHUTDOWN_SCHEMA,
            execution_mode: self.context.mode(),
            evidence_class: self.context.evidence_class(),
            admitted_records: tee_shutdown.admitted_records,
            resolved_records: tee_shutdown.resolved_records,
            terminal_pre_admission_records: exposure_summary.terminal_pre_admission_count,
            tee: tee_shutdown,
            exposure: exposure_summary,
            all_observed_boundaries_accounted: true,
            complete_exposure: false,
            provider_contacted: false,
            scientific_processing: false,
            warning_capability: false,
            throughput_improvement: false,
            latency_improvement: false,
            experimental: true,
            qualification: QUALIFICATION,
        })
    }

    fn record_resolution(
        &mut self,
        tee: ReservedCaptureTeeResolutionV2,
    ) -> Result<ExposureTrackedCaptureResolution, ExposureTrackedCaptureError> {
        if tee.execution_mode != self.context.mode()
            || tee.evidence_class != self.context.evidence_class()
            || tee.provider_contacted
            || tee.complete_exposure
            || tee.scientific_processing
            || tee.warning_capability
        {
            return Err(ExposureTrackedCaptureError::ContextMismatch);
        }
        let pending = self.pending.get(&tee.ingress_ordinal).copied().ok_or(
            ExposureTrackedCaptureError::PendingMissing {
                ingress_ordinal: tee.ingress_ordinal,
            },
        )?;
        let authorization = map_authorization(tee.authorization);
        let capture_reference = tee.capture.as_ref().map(CaptureReceiptReference::from);
        let exposure_event = self.append_exposure(AcquisitionExposureEvent::TeeResolution {
            admission_event_ordinal: pending.admission_event_ordinal,
            authorization,
            resolution: AcquisitionExposureTeeResolutionReference::new(
                CaptureRunLedgerResolutionReceipt {
                    ingress_ordinal: tee.ingress_ordinal,
                    resolution_file: tee.resolution_file.clone(),
                    resolution_sha256: tee.resolution_sha256.clone(),
                },
                capture_reference,
            ),
        })?;
        if self
            .resolution_authorizations
            .contains_key(&tee.ingress_ordinal)
        {
            self.stopped = true;
            self.recovery_required = true;
            return Err(
                ExposureTrackedCaptureError::ResolutionAuthorizationDuplicate {
                    ingress_ordinal: tee.ingress_ordinal,
                },
            );
        }
        self.resolution_authorizations
            .insert(tee.ingress_ordinal, authorization);
        self.pending.remove(&tee.ingress_ordinal);
        if tee.authorization == ReservedCaptureAuthorization::AcquisitionCommitted {
            self.last_durable_record_id = tee
                .capture
                .as_ref()
                .map(|capture| capture.record_id.clone());
        }
        let loss_requires_invalidation = matches!(
            tee.authorization,
            ReservedCaptureAuthorization::BranchLoss
                | ReservedCaptureAuthorization::WithheldAfterStorageViolation
        ) && !self.continuity_stop_recorded;
        let sequence_requires_invalidation = tee.authorization
            == ReservedCaptureAuthorization::AcquisitionCommitted
            && matches!(
                pending.sequence,
                AcquisitionExposureSequenceDisposition::Discontinuity
                    | AcquisitionExposureSequenceDisposition::Reset
                    | AcquisitionExposureSequenceDisposition::LegacyWrap
            );
        let continuity_event = if loss_requires_invalidation {
            let reason = if tee.authorization == ReservedCaptureAuthorization::BranchLoss {
                AcquisitionExposureStopReason::BranchLoss
            } else {
                AcquisitionExposureStopReason::StorageInventoryViolation
            };
            self.append_exposure(AcquisitionExposureEvent::IntakeStopped {
                reason,
                received_event_ordinal: None,
            })?;
            self.stopped = true;
            let event = self.invalidate_continuity(exposure_event.event_ordinal)?;
            self.continuity_stop_recorded = true;
            Some(event)
        } else if sequence_requires_invalidation {
            Some(self.invalidate_continuity(exposure_event.event_ordinal)?)
        } else {
            None
        };
        Ok(ExposureTrackedCaptureResolution {
            schema_version: EXPOSURE_TRACKED_CAPTURE_RESOLUTION_SCHEMA,
            tee,
            exposure_event,
            continuity_event,
            all_observed_boundaries_accounted: false,
            complete_exposure: false,
            provider_contacted: false,
            scientific_processing: false,
            warning_capability: false,
            qualification: QUALIFICATION,
        })
    }

    fn invalidate_continuity(
        &mut self,
        triggering_event_ordinal: u64,
    ) -> Result<AcquisitionExposureEventReceipt, ExposureTrackedCaptureError> {
        let next_generation = self
            .continuity_generation
            .checked_add(1)
            .ok_or(ExposureTrackedCaptureError::AccountingOverflow)?;
        let receipt = self.append_exposure(AcquisitionExposureEvent::ContinuityInvalidated {
            triggering_event_ordinal,
            previous_generation: self.continuity_generation,
            next_generation,
            last_durable_record_id: self.last_durable_record_id.clone(),
        })?;
        self.continuity_generation = next_generation;
        Ok(receipt)
    }

    fn append_exposure(
        &mut self,
        event: AcquisitionExposureEvent,
    ) -> Result<AcquisitionExposureEventReceipt, ExposureTrackedCaptureError> {
        match self.exposure.append(event) {
            Ok(receipt) => Ok(receipt),
            Err(source) => {
                self.stopped = true;
                self.recovery_required = true;
                Err(ExposureTrackedCaptureError::Exposure(source))
            }
        }
    }

    fn attempt_storage_recovery(&self) {
        let _result = recover_acquisition_exposure_ledger(
            self.exposure_storage.clone(),
            self.exposure_maximum_events,
            self.exposure_maximum_object_bytes,
        );
    }
}

fn classify_pre_admission_refusal(
    source: &ReservedCaptureTeeError,
) -> Option<(
    AcquisitionExposureFrameDisposition,
    Option<AcquisitionExposureStopReason>,
)> {
    match source {
        ReservedCaptureTeeError::PayloadTooLarge { .. } => {
            Some((AcquisitionExposureFrameDisposition::BoundRejected, None))
        }
        ReservedCaptureTeeError::ReservationLimit { field, .. } => {
            let (disposition, reason) = match *field {
                "max_records" => (
                    AcquisitionExposureFrameDisposition::ExcludedAfterCapacityStop,
                    AcquisitionExposureStopReason::RecordLimit,
                ),
                "max_original_payload_bytes" => (
                    AcquisitionExposureFrameDisposition::ExcludedAfterReservationStop,
                    AcquisitionExposureStopReason::OriginalPayloadByteLimit,
                ),
                "max_finalized_bytes" => (
                    AcquisitionExposureFrameDisposition::ExcludedAfterReservationStop,
                    AcquisitionExposureStopReason::FinalizedByteLimit,
                ),
                "max_file_count" => (
                    AcquisitionExposureFrameDisposition::ExcludedAfterReservationStop,
                    AcquisitionExposureStopReason::FileCountLimit,
                ),
                "pending_payload_bytes" => (
                    AcquisitionExposureFrameDisposition::ExcludedAfterReservationStop,
                    AcquisitionExposureStopReason::QueuedPayloadLimit,
                ),
                "capacity_stop_threshold" => (
                    AcquisitionExposureFrameDisposition::ExcludedAfterCapacityStop,
                    AcquisitionExposureStopReason::CapacityThreshold,
                ),
                _ => (
                    AcquisitionExposureFrameDisposition::ExcludedAfterReservationStop,
                    AcquisitionExposureStopReason::AdmissionFailure,
                ),
            };
            Some((disposition, Some(reason)))
        }
        ReservedCaptureTeeError::InsufficientAvailableReservation { .. } => Some((
            AcquisitionExposureFrameDisposition::ExcludedAfterReservationStop,
            Some(AcquisitionExposureStopReason::AvailableSpaceReservation),
        )),
        ReservedCaptureTeeError::StorageInventoryViolation { .. }
        | ReservedCaptureTeeError::StorageAggregateViolation { .. }
        | ReservedCaptureTeeError::RunSafety(_) => Some((
            AcquisitionExposureFrameDisposition::ExcludedAfterReservationStop,
            Some(AcquisitionExposureStopReason::StorageInventoryViolation),
        )),
        ReservedCaptureTeeError::Capture(_) => Some((
            AcquisitionExposureFrameDisposition::ExcludedAfterReservationStop,
            Some(AcquisitionExposureStopReason::AdmissionFailure),
        )),
        _ => None,
    }
}

fn map_authorization(value: ReservedCaptureAuthorization) -> AcquisitionExposureAuthorization {
    match value {
        ReservedCaptureAuthorization::AcquisitionCommitted => {
            AcquisitionExposureAuthorization::AcquisitionCommitted
        }
        ReservedCaptureAuthorization::BranchLoss => AcquisitionExposureAuthorization::BranchLoss,
        ReservedCaptureAuthorization::WithheldAfterPriorLoss => {
            AcquisitionExposureAuthorization::WithheldAfterPriorLoss
        }
        ReservedCaptureAuthorization::WithheldAfterStorageViolation => {
            AcquisitionExposureAuthorization::WithheldAfterStorageViolation
        }
        ReservedCaptureAuthorization::CallerCancelled => {
            AcquisitionExposureAuthorization::CallerCancelled
        }
    }
}

pub(crate) fn cross_check_verified_exposure_and_tee(
    exposure: &VerifiedAcquisitionExposureLedger,
    tee: &VerifiedCaptureRunLedgerV2,
) -> bool {
    let mut expected_authorizations = BTreeMap::new();
    for verified_event in exposure.events() {
        if let AcquisitionExposureEvent::TeeResolution {
            authorization,
            resolution,
            ..
        } = verified_event.event()
            && expected_authorizations
                .insert(resolution.ingress_ordinal, *authorization)
                .is_some()
        {
            return false;
        }
    }
    cross_check_exposure_and_tee(exposure, tee, &expected_authorizations)
}

fn cross_check_exposure_and_tee(
    exposure: &VerifiedAcquisitionExposureLedger,
    tee: &VerifiedCaptureRunLedgerV2,
    expected_authorizations: &BTreeMap<u64, AcquisitionExposureAuthorization>,
) -> bool {
    let mut admissions = BTreeSet::new();
    let mut resolutions = BTreeSet::new();
    for verified_event in exposure.events() {
        match verified_event.event() {
            AcquisitionExposureEvent::TeeAdmission { admission, .. } => {
                let Some(observed) = tee.admission_receipt(admission.ingress_ordinal) else {
                    return false;
                };
                if !admissions.insert(admission.ingress_ordinal)
                    || observed.admission_file != admission.admission_file
                    || observed.admission_sha256 != admission.admission_sha256
                    || observed.fingerprint != admission.fingerprint
                {
                    return false;
                }
            }
            AcquisitionExposureEvent::TeeResolution {
                authorization,
                resolution,
                ..
            } => {
                let Some(observed) = tee.resolution_receipt(resolution.ingress_ordinal) else {
                    return false;
                };
                let Some((priority, persistence)) =
                    tee.resolution_dispositions(resolution.ingress_ordinal)
                else {
                    return false;
                };
                let priority_succeeded =
                    matches!(priority, PriorityCaptureDisposition::Verified { .. });
                let expected_capture = match persistence {
                    PersistenceCaptureDisposition::Persisted { capture } => Some(capture),
                    PersistenceCaptureDisposition::QueueFull
                    | PersistenceCaptureDisposition::ChannelClosed
                    | PersistenceCaptureDisposition::CaptureFailed { .. }
                    | PersistenceCaptureDisposition::ShutdownIncomplete => None,
                };
                let branches_succeeded = priority_succeeded && expected_capture.is_some();
                let authorization_agrees = match authorization {
                    AcquisitionExposureAuthorization::BranchLoss => !branches_succeeded,
                    AcquisitionExposureAuthorization::AcquisitionCommitted
                    | AcquisitionExposureAuthorization::WithheldAfterPriorLoss
                    | AcquisitionExposureAuthorization::WithheldAfterStorageViolation
                    | AcquisitionExposureAuthorization::CallerCancelled => branches_succeeded,
                };
                if !resolutions.insert(resolution.ingress_ordinal)
                    || expected_authorizations.get(&resolution.ingress_ordinal)
                        != Some(authorization)
                    || observed.resolution_file != resolution.resolution_file
                    || observed.resolution_sha256 != resolution.resolution_sha256
                    || expected_capture != resolution.capture.as_ref()
                    || !authorization_agrees
                {
                    return false;
                }
            }
            _ => {}
        }
    }
    let admission_count = tee.summary().admission_count;
    let resolution_count = tee.summary().resolution_count;
    u64::try_from(admissions.len()) == Ok(admission_count)
        && u64::try_from(resolutions.len()) == Ok(resolution_count)
        && expected_authorizations.len() == resolutions.len()
        && (1..=admission_count).all(|ordinal| admissions.contains(&ordinal))
        && (1..=resolution_count).all(|ordinal| resolutions.contains(&ordinal))
}

fn require_distinct_identities(
    raw: CaptureStorageIdentity,
    tee: CaptureStorageIdentity,
    exposure: CaptureStorageIdentity,
) -> Result<(), ExposureTrackedCaptureError> {
    if raw == tee || raw == exposure || tee == exposure {
        Err(ExposureTrackedCaptureError::AliasedStorageRoots)
    } else {
        Ok(())
    }
}

fn require_empty_root(
    root: &'static str,
    storage: &dyn CaptureStorage,
) -> Result<(), ExposureTrackedCaptureError> {
    let observed = storage.list_file_names()?.len();
    if observed == 0 {
        Ok(())
    } else {
        Err(ExposureTrackedCaptureError::NonEmptyRoot { root, observed })
    }
}

#[derive(Debug, Error)]
pub enum ExposureTrackedCaptureError {
    #[error(transparent)]
    Exposure(#[from] AcquisitionExposureError),
    #[error(transparent)]
    Ledger(#[from] eew_capture::CaptureRunLedgerError),
    #[error(transparent)]
    Storage(#[from] eew_capture::CaptureError),
    #[error(transparent)]
    Tee(#[from] ReservedCaptureTeeError),
    #[error("exposure-tracked capture is restricted to injected local fixtures")]
    RegisteredLiveUnavailable,
    #[error("capture-tee and exposure-ledger registrations disagree")]
    RegistrationMismatch,
    #[error("exposure-ledger event bound {observed} is smaller than required {required}")]
    ExposureEventBudget { observed: u64, required: u64 },
    #[error("`{root}` storage lacks a stable identity")]
    StorageIdentityUnavailable { root: &'static str },
    #[error("raw, capture-tee-ledger, and exposure-ledger roots must be pairwise distinct")]
    AliasedStorageRoots,
    #[error(
        "`{root}` storage must be empty before composition start, observed {observed} object(s)"
    )]
    NonEmptyRoot { root: &'static str, observed: usize },
    #[error("exposure-tracked capture execution context disagrees")]
    ContextMismatch,
    #[error("exposure-tracked capture intake is stopped")]
    IntakeStopped,
    #[error("exposure-tracked capture tee is missing")]
    TeeMissing,
    #[error("pending exposure admission {ingress_ordinal} is duplicated")]
    PendingDuplicate { ingress_ordinal: u64 },
    #[error("resolution authorization {ingress_ordinal} is duplicated")]
    ResolutionAuthorizationDuplicate { ingress_ordinal: u64 },
    #[error("pending exposure admission {ingress_ordinal} is missing")]
    PendingMissing { ingress_ordinal: u64 },
    #[error("exposure shutdown retained {observed} pending admission(s)")]
    PendingAtShutdown { observed: usize },
    #[error("exposure/raw/tee final accounting or claim cross-check disagrees")]
    FinalCrossCheckMismatch,
    #[error("composition stopped at an explicit recovery-required boundary")]
    RecoveryRequiredBoundary,
    #[error("exposure-tracked capture accounting overflowed")]
    AccountingOverflow,
    #[error("application owner requested an unsupported terminal frame disposition")]
    InvalidOwnerTerminalDisposition,
    #[error("application owner supplied an invalid terminal-event relation")]
    InvalidOwnerTerminalRelation,
}

#[cfg(test)]
mod tests {
    use std::{
        error::Error,
        path::PathBuf,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
    };

    use eew_capture::{
        AcquisitionExposureLedgerRegistration, AcquisitionExposureLedgerStatus, CaptureError,
        CaptureRunExecutionContext, CaptureRunLedgerBounds, CaptureRunLedgerRegistrationV2,
        CaptureRunLedgerStatus, CaptureStorage, CaptureStorageIdentity, FilesystemCaptureStorage,
        MAX_ACQUISITION_EXPOSURE_OBJECT_BYTES, verify_acquisition_exposure_ledger,
        verify_capture_run_ledger_v2,
    };
    use eew_domain::{
        EndpointId, EvidenceClass, MonotonicTimestamp, ProviderId, RawRecordMetadata,
        RawTransportRecord, RecordIdentity, RecordSequence, ServerReceiptTimestamp, SourceIdentity,
        TransportSessionId, UtcTimestamp,
    };
    use tempfile::TempDir;

    use crate::{
        AppConfig, ConfigValidationContext, ExactPriorityCaptureVerifier,
        PriorityCaptureVerificationFailure, PriorityCaptureVerifier, ReservedCaptureAuthorization,
        ValidatedCaptureRunPolicy, ValidatedConfig,
    };

    use super::*;

    struct FailTeeAdmissionExposureStorage {
        inner: FilesystemCaptureStorage,
        failed: AtomicBool,
    }

    struct FailTeeAdmissionReadbackOnceStorage {
        inner: FilesystemCaptureStorage,
        failed: AtomicBool,
        fail_next_read: AtomicBool,
    }

    impl CaptureStorage for FailTeeAdmissionExposureStorage {
        fn storage_identity(&self) -> Option<CaptureStorageIdentity> {
            CaptureStorage::storage_identity(&self.inner)
        }

        fn write_immutable(&self, file_name: &str, bytes: &[u8]) -> Result<(), CaptureError> {
            if file_name.ends_with(".acquisition-exposure-event.json")
                && bytes
                    .windows(b"\"event_type\":\"tee_admission\"".len())
                    .any(|window| window == b"\"event_type\":\"tee_admission\"")
                && !self.failed.swap(true, Ordering::SeqCst)
            {
                return Err(CaptureError::StorageFailure {
                    operation: "registered_exposure_admission_failure",
                    message: "injected exposure admission write refusal".to_owned(),
                });
            }
            self.inner.write_immutable(file_name, bytes)
        }

        fn read(&self, file_name: &str) -> Result<Vec<u8>, CaptureError> {
            self.inner.read(file_name)
        }

        fn read_optional(&self, file_name: &str) -> Result<Option<Vec<u8>>, CaptureError> {
            self.inner.read_optional(file_name)
        }

        fn list_file_names(&self) -> Result<Vec<String>, CaptureError> {
            self.inner.list_file_names()
        }
    }

    impl CaptureStorage for FailTeeAdmissionReadbackOnceStorage {
        fn storage_identity(&self) -> Option<CaptureStorageIdentity> {
            CaptureStorage::storage_identity(&self.inner)
        }

        fn write_immutable(&self, file_name: &str, bytes: &[u8]) -> Result<(), CaptureError> {
            self.inner.write_immutable(file_name, bytes)?;
            if file_name.ends_with(".acquisition-exposure-event.json")
                && bytes
                    .windows(b"\"event_type\":\"tee_admission\"".len())
                    .any(|window| window == b"\"event_type\":\"tee_admission\"")
                && !self.failed.swap(true, Ordering::SeqCst)
            {
                self.fail_next_read.store(true, Ordering::SeqCst);
            }
            Ok(())
        }

        fn read(&self, file_name: &str) -> Result<Vec<u8>, CaptureError> {
            if file_name.ends_with(".acquisition-exposure-event.json")
                && self.fail_next_read.swap(false, Ordering::SeqCst)
            {
                return Err(CaptureError::StorageFailure {
                    operation: "registered_exposure_admission_readback_failure",
                    message: "injected exposure admission read-back refusal".to_owned(),
                });
            }
            self.inner.read(file_name)
        }

        fn read_optional(&self, file_name: &str) -> Result<Option<Vec<u8>>, CaptureError> {
            self.inner.read_optional(file_name)
        }

        fn list_file_names(&self) -> Result<Vec<String>, CaptureError> {
            self.inner.list_file_names()
        }
    }

    fn policy() -> Result<ValidatedCaptureRunPolicy, Box<dyn Error>> {
        let source = r#"
            schema_version = 2
            [runtime]
            channel_capacity = 4
            [capture]
            max_payload_bytes = 1024
            [capture.run_safety]
            max_duration_millis = 60000
            capacity_check_interval_millis = 1000
            max_records = 8
            max_original_payload_bytes = 8192
            max_finalized_bytes = 2000000
            max_temporary_bytes = 262144
            max_file_count = 16
            max_staging_bytes = 131072
            warning_free_bytes = 524288
            stop_free_bytes = 262144
            reserved_operator_bytes = 131072
            [capture.data_directory]
            kind = "platform_data"
            relative = "experimental-eew/exposure-fixture"
            [provider]
            enabled = false
        "#;
        let raw: AppConfig = toml::from_str(source)?;
        let validated = ValidatedConfig::validate(
            raw,
            &ConfigValidationContext::new(None, PathBuf::from("C:/fixture-data")),
        )?;
        Ok(*validated.capture_run_policy().ok_or("policy missing")?)
    }

    fn context() -> Result<CaptureRunExecutionContext, eew_capture::CaptureRunLedgerError> {
        CaptureRunExecutionContext::injected_local_fixture(EvidenceClass::SyntheticFaultInjection)
    }

    fn tee_registration(
        run_id: &str,
        context: CaptureRunExecutionContext,
    ) -> Result<CaptureRunLedgerRegistrationV2, eew_capture::CaptureRunLedgerError> {
        CaptureRunLedgerRegistrationV2::new(
            run_id,
            context,
            CaptureRunLedgerBounds::new(8, 4, 4, 4, 1_000, 2_000)?,
        )
    }

    fn exposure_registration(
        run_id: &str,
        context: CaptureRunExecutionContext,
    ) -> Result<AcquisitionExposureLedgerRegistration, AcquisitionExposureError> {
        AcquisitionExposureLedgerRegistration::new(
            run_id,
            context,
            48,
            MAX_ACQUISITION_EXPOSURE_OBJECT_BYTES,
        )
    }

    fn record(sequence: u64, payload: &[u8]) -> Result<RawTransportRecord, Box<dyn Error>> {
        Ok(RawTransportRecord::new(
            RawRecordMetadata::new(
                RecordIdentity::new(
                    ProviderId::new("fixture-provider")?,
                    EndpointId::new("fixture://exposure-composition")?,
                    TransportSessionId::new("fixture-session")?,
                    SourceIdentity::new("FDSN:XX_TEST_00_BHZ", "FDSN:XX_TEST_00_BHZ")?,
                    RecordSequence::new(sequence)?,
                ),
                ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(
                    1_800_000_000_000_000_000_i64 + i64::try_from(sequence)?,
                )?),
                MonotonicTimestamp::from_nanos(sequence),
                EvidenceClass::SyntheticFaultInjection,
            ),
            payload.to_vec(),
        )?)
    }

    fn default_record(sequence: u64) -> Result<RawTransportRecord, Box<dyn Error>> {
        record(sequence, &[0, 1, u8::try_from(sequence)?, 255])
    }

    fn start(
        verifier: Arc<dyn PriorityCaptureVerifier>,
    ) -> Result<(ExposureTrackedCaptureTeeIngress, TempDir, TempDir, TempDir), Box<dyn Error>> {
        let capture_directory = TempDir::new()?;
        let tee_directory = TempDir::new()?;
        let exposure_directory = TempDir::new()?;
        let context = context()?;
        let ingress = ExposureTrackedCaptureTeeIngress::start(
            Arc::new(FilesystemCaptureStorage::new(capture_directory.path())?),
            Arc::new(FilesystemCaptureStorage::new(tee_directory.path())?),
            Arc::new(FilesystemCaptureStorage::new(exposure_directory.path())?),
            verifier,
            ExposureTrackedCaptureConfiguration::new(
                tee_registration("exposure-composition", context.clone())?,
                exposure_registration("exposure-composition", context)?,
                policy()?,
                1_024,
            ),
        )?;
        Ok((
            ingress,
            capture_directory,
            tee_directory,
            exposure_directory,
        ))
    }

    #[tokio::test]
    async fn multiple_successes_are_received_admitted_resolved_and_finally_cross_checked()
    -> Result<(), Box<dyn Error>> {
        let (mut ingress, _capture, _tee, _exposure) =
            start(Arc::new(ExactPriorityCaptureVerifier))?;
        for sequence in 1..=2 {
            let admission = ingress
                .submit(
                    default_record(sequence)?,
                    sequence * 10,
                    if sequence == 1 {
                        AcquisitionExposureSequenceDisposition::First
                    } else {
                        AcquisitionExposureSequenceDisposition::Contiguous
                    },
                )
                .await?;
            let ExposureTrackedCaptureAdmission::Admitted { tee, .. } = admission else {
                return Err("unique frame was excluded".into());
            };
            assert_eq!(tee.ingress_ordinal, sequence);
        }
        for expected in 1..=2 {
            let resolution = ingress
                .next_resolution()
                .await?
                .ok_or("resolution missing")?;
            assert_eq!(resolution.tee.ingress_ordinal, expected);
            assert_eq!(
                resolution.tee.authorization,
                ReservedCaptureAuthorization::AcquisitionCommitted
            );
            assert!(resolution.continuity_event.is_none());
        }
        let shutdown = ingress.shutdown().await?;
        assert_eq!(shutdown.admitted_records, 2);
        assert_eq!(shutdown.resolved_records, 2);
        assert_eq!(shutdown.tee.acquisition_committed_records, 2);
        assert_eq!(shutdown.exposure.tee_admission_count, 2);
        assert_eq!(shutdown.exposure.tee_resolution_count, 2);
        assert!(shutdown.all_observed_boundaries_accounted);
        assert!(shutdown.exposure.all_observed_boundaries_accounted);
        assert!(!shutdown.complete_exposure);
        assert!(!shutdown.provider_contacted);
        Ok(())
    }

    #[tokio::test]
    async fn identical_duplicate_is_terminally_excluded_without_a_second_tee_admission()
    -> Result<(), Box<dyn Error>> {
        let (mut ingress, _capture, _tee, _exposure) =
            start(Arc::new(ExactPriorityCaptureVerifier))?;
        let original = default_record(1)?;
        assert!(matches!(
            ingress
                .submit(
                    original.clone(),
                    1,
                    AcquisitionExposureSequenceDisposition::First,
                )
                .await?,
            ExposureTrackedCaptureAdmission::Admitted { .. }
        ));
        let duplicate = ingress
            .submit(
                original,
                2,
                AcquisitionExposureSequenceDisposition::Contiguous,
            )
            .await?;
        assert!(matches!(
            duplicate,
            ExposureTrackedCaptureAdmission::Excluded {
                frame_disposition: AcquisitionExposureFrameDisposition::DuplicateIdentical,
                ..
            }
        ));
        let resolution = ingress
            .next_resolution()
            .await?
            .ok_or("resolution missing")?;
        assert_eq!(
            resolution.tee.authorization,
            ReservedCaptureAuthorization::AcquisitionCommitted
        );
        let shutdown = ingress.shutdown().await?;
        assert_eq!(shutdown.admitted_records, 1);
        assert_eq!(shutdown.terminal_pre_admission_records, 1);
        assert_eq!(shutdown.exposure.received_frame_count, 2);
        assert_eq!(shutdown.exposure.tee_admission_count, 1);
        assert!(shutdown.all_observed_boundaries_accounted);
        Ok(())
    }

    #[tokio::test]
    async fn conflicting_duplicate_stops_intake_and_invalidates_continuity()
    -> Result<(), Box<dyn Error>> {
        let (mut ingress, _capture, _tee, _exposure) =
            start(Arc::new(ExactPriorityCaptureVerifier))?;
        ingress
            .submit(
                record(1, b"ORIGINAL")?,
                1,
                AcquisitionExposureSequenceDisposition::First,
            )
            .await?;
        let conflicting = ingress
            .submit(
                record(1, b"CONFLICT")?,
                2,
                AcquisitionExposureSequenceDisposition::Contiguous,
            )
            .await?;
        assert!(matches!(
            &conflicting,
            ExposureTrackedCaptureAdmission::Excluded {
                frame_disposition: AcquisitionExposureFrameDisposition::DuplicateConflicting,
                continuity_event: Some(_),
                ..
            }
        ));
        let serialized = serde_json::to_value(&conflicting)?;
        assert_eq!(
            serialized
                .get("schema_version")
                .and_then(|value| value.as_str()),
            Some(EXPOSURE_TRACKED_CAPTURE_ADMISSION_SCHEMA)
        );
        assert!(serialized.get("continuity_event").is_none());
        assert!(!ingress.accepting_records());
        ingress
            .next_resolution()
            .await?
            .ok_or("resolution missing")?;
        let shutdown = ingress.shutdown().await?;
        assert_eq!(shutdown.exposure.continuity_generation, 1);
        assert_eq!(shutdown.terminal_pre_admission_records, 1);
        assert!(shutdown.all_observed_boundaries_accounted);
        Ok(())
    }

    struct RejectingVerifier;

    impl PriorityCaptureVerifier for RejectingVerifier {
        fn verify(
            &self,
            _record: &RawTransportRecord,
            _admitted: &eew_capture::CaptureRecordFingerprint,
        ) -> Result<eew_capture::CaptureRecordFingerprint, PriorityCaptureVerificationFailure>
        {
            Err(
                PriorityCaptureVerificationFailure::new("registered_failure")
                    .expect("registered fixture category must be valid"),
            )
        }
    }

    #[tokio::test]
    async fn branch_loss_is_durable_before_continuity_invalidation_and_finalization()
    -> Result<(), Box<dyn Error>> {
        let (mut ingress, _capture, _tee, _exposure) = start(Arc::new(RejectingVerifier))?;
        ingress
            .submit(
                default_record(1)?,
                1,
                AcquisitionExposureSequenceDisposition::First,
            )
            .await?;
        let resolution = ingress
            .next_resolution()
            .await?
            .ok_or("resolution missing")?;
        assert_eq!(
            resolution.tee.authorization,
            ReservedCaptureAuthorization::BranchLoss
        );
        assert!(resolution.continuity_event.is_some());
        assert!(!ingress.accepting_records());
        let shutdown = ingress.shutdown().await?;
        assert_eq!(shutdown.tee.branch_loss_records, 1);
        assert_eq!(shutdown.exposure.branch_loss_count, 1);
        assert_eq!(shutdown.exposure.continuity_generation, 1);
        assert!(shutdown.all_observed_boundaries_accounted);
        Ok(())
    }

    #[tokio::test]
    async fn committed_sequence_discontinuity_invalidates_before_resolution_is_exposed()
    -> Result<(), Box<dyn Error>> {
        let (mut ingress, _capture, _tee, _exposure) =
            start(Arc::new(ExactPriorityCaptureVerifier))?;
        ingress
            .submit(
                default_record(1)?,
                1,
                AcquisitionExposureSequenceDisposition::Discontinuity,
            )
            .await?;
        let resolution = ingress
            .next_resolution()
            .await?
            .ok_or("resolution missing")?;
        assert_eq!(
            resolution.tee.authorization,
            ReservedCaptureAuthorization::AcquisitionCommitted
        );
        assert!(resolution.continuity_event.is_some());
        assert!(ingress.accepting_records());

        ingress
            .submit(
                default_record(2)?,
                2,
                AcquisitionExposureSequenceDisposition::Contiguous,
            )
            .await?;
        let contiguous = ingress
            .next_resolution()
            .await?
            .ok_or("second resolution missing")?;
        assert!(contiguous.continuity_event.is_none());
        let shutdown = ingress.shutdown().await?;
        assert_eq!(shutdown.exposure.continuity_generation, 1);
        assert!(shutdown.all_observed_boundaries_accounted);
        Ok(())
    }

    #[tokio::test]
    async fn shutdown_classifies_unobserved_success_as_caller_cancelled()
    -> Result<(), Box<dyn Error>> {
        let (mut ingress, _capture, _tee, _exposure) =
            start(Arc::new(ExactPriorityCaptureVerifier))?;
        ingress
            .submit(
                default_record(1)?,
                1,
                AcquisitionExposureSequenceDisposition::First,
            )
            .await?;
        let shutdown = ingress.shutdown().await?;
        assert_eq!(shutdown.tee.caller_cancelled_after_admission_records, 1);
        assert_eq!(shutdown.exposure.caller_cancelled_count, 1);
        assert_eq!(shutdown.exposure.unresolved_tee_admissions, 0);
        assert!(shutdown.all_observed_boundaries_accounted);
        Ok(())
    }

    #[tokio::test]
    async fn complete_oversized_frame_is_terminally_rejected_before_tee_admission()
    -> Result<(), Box<dyn Error>> {
        let (mut ingress, _capture, _tee, _exposure) =
            start(Arc::new(ExactPriorityCaptureVerifier))?;
        let oversized = vec![7_u8; 1_025];
        let excluded = ingress
            .submit(
                record(1, &oversized)?,
                1,
                AcquisitionExposureSequenceDisposition::First,
            )
            .await?;
        assert!(matches!(
            excluded,
            ExposureTrackedCaptureAdmission::Excluded {
                frame_disposition: AcquisitionExposureFrameDisposition::BoundRejected,
                ..
            }
        ));
        assert!(ingress.accepting_records());

        ingress
            .submit(
                default_record(2)?,
                2,
                AcquisitionExposureSequenceDisposition::Contiguous,
            )
            .await?;
        ingress
            .next_resolution()
            .await?
            .ok_or("resolution missing")?;
        let shutdown = ingress.shutdown().await?;
        assert_eq!(shutdown.exposure.received_frame_count, 2);
        assert_eq!(shutdown.exposure.terminal_pre_admission_count, 1);
        assert_eq!(shutdown.exposure.tee_admission_count, 1);
        assert!(shutdown.all_observed_boundaries_accounted);
        Ok(())
    }

    #[tokio::test]
    async fn event_reserve_stops_reads_before_a_duplicate_can_exhaust_the_ledger()
    -> Result<(), Box<dyn Error>> {
        let (mut ingress, _capture, _tee, _exposure) =
            start(Arc::new(ExactPriorityCaptureVerifier))?;
        ingress
            .submit(
                default_record(1)?,
                1,
                AcquisitionExposureSequenceDisposition::First,
            )
            .await?;
        ingress
            .next_resolution()
            .await?
            .ok_or("resolution missing")?;

        let mut duplicate_count = 0_u64;
        while ingress.accepting_records() {
            duplicate_count += 1;
            assert!(
                duplicate_count <= 20,
                "event reserve failed to close intake"
            );
            let excluded = ingress
                .submit(
                    default_record(1)?,
                    100 + duplicate_count,
                    AcquisitionExposureSequenceDisposition::Contiguous,
                )
                .await?;
            assert!(matches!(
                excluded,
                ExposureTrackedCaptureAdmission::Excluded {
                    frame_disposition: AcquisitionExposureFrameDisposition::DuplicateIdentical,
                    ..
                }
            ));
        }
        assert!(duplicate_count > 0);
        let shutdown = ingress.shutdown().await?;
        assert_eq!(shutdown.exposure.received_frame_count, duplicate_count + 1);
        assert_eq!(
            shutdown.exposure.terminal_pre_admission_count,
            duplicate_count
        );
        assert!(shutdown.all_observed_boundaries_accounted);
        Ok(())
    }

    #[tokio::test]
    async fn exposure_admission_write_failure_stops_and_recovers_without_inventing_a_link()
    -> Result<(), Box<dyn Error>> {
        let capture_directory = TempDir::new()?;
        let tee_directory = TempDir::new()?;
        let exposure_directory = TempDir::new()?;
        let capture = Arc::new(FilesystemCaptureStorage::new(capture_directory.path())?);
        let tee_storage = Arc::new(FilesystemCaptureStorage::new(tee_directory.path())?);
        let exposure_storage = Arc::new(FailTeeAdmissionExposureStorage {
            inner: FilesystemCaptureStorage::new(exposure_directory.path())?,
            failed: AtomicBool::new(false),
        });
        let context = context()?;
        let mut ingress = ExposureTrackedCaptureTeeIngress::start(
            capture,
            tee_storage.clone(),
            exposure_storage.clone(),
            Arc::new(ExactPriorityCaptureVerifier),
            ExposureTrackedCaptureConfiguration::new(
                tee_registration("exposure-write-failure", context.clone())?,
                exposure_registration("exposure-write-failure", context)?,
                policy()?,
                1_024,
            ),
        )?;
        assert!(
            ingress
                .submit(
                    default_record(1)?,
                    1,
                    AcquisitionExposureSequenceDisposition::First,
                )
                .await
                .is_err()
        );
        assert!(!ingress.accepting_records());
        assert!(matches!(
            ingress.shutdown().await,
            Err(ExposureTrackedCaptureError::RecoveryRequiredBoundary)
        ));
        let exposure = verify_acquisition_exposure_ledger(
            exposure_storage.as_ref(),
            48,
            MAX_ACQUISITION_EXPOSURE_OBJECT_BYTES,
        )?;
        assert_eq!(
            exposure.summary().status,
            AcquisitionExposureLedgerStatus::FinalizedRecovered
        );
        assert_eq!(exposure.summary().received_frame_count, 1);
        assert_eq!(exposure.summary().tee_admission_count, 0);
        assert_eq!(exposure.summary().unresolved_received_frames, 1);
        assert!(!exposure.summary().all_observed_boundaries_accounted);
        let tee = verify_capture_run_ledger_v2(tee_storage.as_ref(), 8)?;
        assert_eq!(
            tee.summary().status,
            CaptureRunLedgerStatus::FinalizedNormal
        );
        assert_eq!(tee.summary().admission_count, 1);
        assert_eq!(tee.summary().resolution_count, 1);
        Ok(())
    }

    #[tokio::test]
    async fn durable_admission_with_failed_readback_recovers_from_storage_not_stale_memory()
    -> Result<(), Box<dyn Error>> {
        let capture_directory = TempDir::new()?;
        let tee_directory = TempDir::new()?;
        let exposure_directory = TempDir::new()?;
        let capture = Arc::new(FilesystemCaptureStorage::new(capture_directory.path())?);
        let tee_storage = Arc::new(FilesystemCaptureStorage::new(tee_directory.path())?);
        let exposure_storage = Arc::new(FailTeeAdmissionReadbackOnceStorage {
            inner: FilesystemCaptureStorage::new(exposure_directory.path())?,
            failed: AtomicBool::new(false),
            fail_next_read: AtomicBool::new(false),
        });
        let context = context()?;
        let mut ingress = ExposureTrackedCaptureTeeIngress::start(
            capture,
            tee_storage.clone(),
            exposure_storage.clone(),
            Arc::new(ExactPriorityCaptureVerifier),
            ExposureTrackedCaptureConfiguration::new(
                tee_registration("exposure-readback-failure", context.clone())?,
                exposure_registration("exposure-readback-failure", context)?,
                policy()?,
                1_024,
            ),
        )?;
        assert!(
            ingress
                .submit(
                    default_record(1)?,
                    1,
                    AcquisitionExposureSequenceDisposition::First,
                )
                .await
                .is_err()
        );
        assert!(!ingress.accepting_records());
        assert!(matches!(
            ingress.shutdown().await,
            Err(ExposureTrackedCaptureError::RecoveryRequiredBoundary)
        ));

        let exposure = verify_acquisition_exposure_ledger(
            exposure_storage.as_ref(),
            48,
            MAX_ACQUISITION_EXPOSURE_OBJECT_BYTES,
        )?;
        assert_eq!(
            exposure.summary().status,
            AcquisitionExposureLedgerStatus::FinalizedRecovered
        );
        assert_eq!(exposure.summary().received_frame_count, 1);
        assert_eq!(exposure.summary().tee_admission_count, 1);
        assert_eq!(exposure.summary().unresolved_received_frames, 0);
        assert_eq!(exposure.summary().unresolved_tee_admissions, 1);
        assert!(!exposure.summary().all_observed_boundaries_accounted);
        let tee = verify_capture_run_ledger_v2(tee_storage.as_ref(), 8)?;
        assert_eq!(
            tee.summary().status,
            CaptureRunLedgerStatus::FinalizedNormal
        );
        assert_eq!(tee.summary().admission_count, 1);
        assert_eq!(tee.summary().resolution_count, 1);
        Ok(())
    }

    #[test]
    fn constructor_rejects_small_event_budget_and_root_aliasing() -> Result<(), Box<dyn Error>> {
        let capture_directory = TempDir::new()?;
        let tee_directory = TempDir::new()?;
        let exposure_directory = TempDir::new()?;
        let context = context()?;
        let capture = Arc::new(FilesystemCaptureStorage::new(capture_directory.path())?);
        let tee = Arc::new(FilesystemCaptureStorage::new(tee_directory.path())?);
        let exposure = Arc::new(FilesystemCaptureStorage::new(exposure_directory.path())?);
        let small = AcquisitionExposureLedgerRegistration::new(
            "small-budget",
            context.clone(),
            47,
            MAX_ACQUISITION_EXPOSURE_OBJECT_BYTES,
        )?;
        assert!(matches!(
            ExposureTrackedCaptureTeeIngress::start(
                capture.clone(),
                tee.clone(),
                exposure,
                Arc::new(ExactPriorityCaptureVerifier),
                ExposureTrackedCaptureConfiguration::new(
                    tee_registration("small-budget", context.clone())?,
                    small,
                    policy()?,
                    1_024,
                ),
            ),
            Err(ExposureTrackedCaptureError::ExposureEventBudget {
                observed: 47,
                required: 48,
            })
        ));
        let same_root: Arc<dyn CaptureStorage> = capture.clone();
        assert!(matches!(
            ExposureTrackedCaptureTeeIngress::start(
                capture,
                tee,
                same_root,
                Arc::new(ExactPriorityCaptureVerifier),
                ExposureTrackedCaptureConfiguration::new(
                    tee_registration("aliased-roots", context.clone())?,
                    exposure_registration("aliased-roots", context)?,
                    policy()?,
                    1_024,
                ),
            ),
            Err(ExposureTrackedCaptureError::AliasedStorageRoots)
        ));
        Ok(())
    }
}
