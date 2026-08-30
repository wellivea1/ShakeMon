//! Application-owned RT0 ordinary-log JSON-lines sink.
//!
//! This adapter accepts only an already-opened empty regular file and writes the
//! canonical bytes supplied by `eew-core`. It has no path-opening, rotation,
//! network, upload, provider, or free-form error surface. The caller remains
//! responsible for proving that the preopened handle belongs to the registered
//! local host boundary and is deleted within the registered retention ceiling.

use std::{fs::File, io::Write};

use eew_core::{
    MAX_RT0_ORDINARY_LOG_TOTAL_BYTES, Rt0OrdinaryLogSink, Rt0OrdinaryLogSinkFailure,
    ValidatedRt0OrdinaryLogEvent, ValidatedRt0OrdinaryLogSinkRegistration,
};
use thiserror::Error;

/// Fixed, content-free preparation failure for the application-owned file sink.
#[derive(Clone, Copy, Debug, Error, Eq, PartialEq)]
pub enum Rt0LocalJsonLineSinkError {
    #[error("RT0 ordinary-log file metadata is unavailable")]
    MetadataUnavailable,
    #[error("RT0 ordinary-log handle is not a regular file")]
    NotRegularFile,
    #[error("RT0 ordinary-log file must be empty before this single run")]
    NotEmpty,
}

/// A no-retry JSON-lines writer over one externally prepared local file handle.
pub struct Rt0PreopenedLocalJsonLineSink {
    file: File,
    registration: ValidatedRt0OrdinaryLogSinkRegistration,
    events_written: u64,
    bytes_written: u64,
    failed: bool,
}

impl Rt0PreopenedLocalJsonLineSink {
    /// Consumes one preopened, empty regular file. No path is accepted or
    /// retained, so preparation failures cannot disclose one.
    pub fn from_preopened_empty_file(
        file: File,
        registration: ValidatedRt0OrdinaryLogSinkRegistration,
    ) -> Result<Self, Rt0LocalJsonLineSinkError> {
        let metadata = file
            .metadata()
            .map_err(|_| Rt0LocalJsonLineSinkError::MetadataUnavailable)?;
        if !metadata.file_type().is_file() {
            return Err(Rt0LocalJsonLineSinkError::NotRegularFile);
        }
        if metadata.len() != 0 {
            return Err(Rt0LocalJsonLineSinkError::NotEmpty);
        }
        Ok(Self {
            file,
            registration,
            events_written: 0,
            bytes_written: 0,
            failed: false,
        })
    }

    #[must_use]
    pub const fn events_written(&self) -> u64 {
        self.events_written
    }

    /// Includes one newline delimiter per successfully flushed event.
    #[must_use]
    pub const fn bytes_written(&self) -> u64 {
        self.bytes_written
    }

    #[must_use]
    pub const fn provider_contacted(&self) -> bool {
        false
    }

    #[must_use]
    pub const fn automatic_upload(&self) -> bool {
        false
    }

    #[must_use]
    pub const fn failed(&self) -> bool {
        self.failed
    }
}

impl Rt0OrdinaryLogSink for Rt0PreopenedLocalJsonLineSink {
    fn registration(&self) -> &ValidatedRt0OrdinaryLogSinkRegistration {
        &self.registration
    }

    fn emit(
        &mut self,
        event: &ValidatedRt0OrdinaryLogEvent,
    ) -> Result<(), Rt0OrdinaryLogSinkFailure> {
        if self.failed {
            return Err(Rt0OrdinaryLogSinkFailure::Unavailable);
        }
        let result = self.emit_once(event);
        if result.is_err() {
            self.failed = true;
        }
        result
    }
}

impl Rt0PreopenedLocalJsonLineSink {
    fn emit_once(
        &mut self,
        event: &ValidatedRt0OrdinaryLogEvent,
    ) -> Result<(), Rt0OrdinaryLogSinkFailure> {
        if event.registration_id() != self.registration.registration_id()
            || event.run_id() != self.registration.run_id()
        {
            return Err(Rt0OrdinaryLogSinkFailure::RegistrationMismatch);
        }
        let expected_ordinal = self
            .events_written
            .checked_add(1)
            .ok_or(Rt0OrdinaryLogSinkFailure::CapacityExceeded)?;
        if event.event_ordinal() != expected_ordinal {
            return Err(Rt0OrdinaryLogSinkFailure::SequenceMismatch);
        }
        let event_bytes = u64::try_from(event.canonical_bytes().len())
            .map_err(|_| Rt0OrdinaryLogSinkFailure::CapacityExceeded)?
            .checked_add(1)
            .ok_or(Rt0OrdinaryLogSinkFailure::CapacityExceeded)?;
        let next_total = self
            .bytes_written
            .checked_add(event_bytes)
            .ok_or(Rt0OrdinaryLogSinkFailure::CapacityExceeded)?;
        if next_total > MAX_RT0_ORDINARY_LOG_TOTAL_BYTES {
            return Err(Rt0OrdinaryLogSinkFailure::CapacityExceeded);
        }
        self.file
            .write_all(event.canonical_bytes())
            .map_err(|_| Rt0OrdinaryLogSinkFailure::WriteFailed)?;
        self.file
            .write_all(b"\n")
            .map_err(|_| Rt0OrdinaryLogSinkFailure::WriteFailed)?;
        self.file
            .flush()
            .map_err(|_| Rt0OrdinaryLogSinkFailure::FlushFailed)?;
        self.events_written = self
            .events_written
            .checked_add(1)
            .ok_or(Rt0OrdinaryLogSinkFailure::CapacityExceeded)?;
        self.bytes_written = next_total;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::{error::Error, fs, io::Write as _};

    use eew_capture::CAPTURE_COMPRESSION_PROFILE_V2;
    use eew_core::{
        ActivationEvidenceReference, ActivationGate, MAX_RT0_CONTROL_ARTIFACT_BYTES,
        RT0_CONTROL_READER_SCHEMA, RT0_CONTROL_REGISTRATION_SCHEMA,
        RT0_DELETION_INTENT_FILE_SUFFIX, RT0_DELETION_INTENT_SCHEMA,
        RT0_DELETION_REGISTRATION_FILE_SUFFIX, RT0_DELETION_REGISTRATION_SCHEMA,
        RT0_METRICS_SCHEMA, RT0_ORDINARY_LOG_ALLOWED_FIELDS, RT0_RESULT_REVISION_FILE_SUFFIX,
        RT0_RESULT_SCHEMA, RT0_RETENTION_TOMBSTONE_FILE_SUFFIX, RT0_RETENTION_TOMBSTONE_SCHEMA,
        RT0_REVOCATION_SCHEMA, RawCaptureActivation, Rt0ClaimLimits, Rt0ControlRegistration,
        Rt0OrdinaryLogEmitter, Rt0OrdinaryLogMeasure, Rt0OrdinaryLogObservation, Rt0StopReason,
        ValidatedRawCaptureActivation, ValidatedRt0ControlRegistration,
        ValidatedRt0OrdinaryLogContext, ValidatedRt0OrdinaryLogSinkRegistration,
        prepare_rt0_control_registration, prepare_rt0_ordinary_log_context,
        prepare_rt0_ordinary_log_sink_registration, verify_raw_capture_activation_bytes,
        verify_rt0_ordinary_log_event_bytes,
    };
    use tempfile::TempDir;

    use super::*;

    const ATTRIBUTION: &str =
        "Data source: EPOS-France FR network, DOI 10.15778/RESIF.FR, licensed CC BY 4.0.";

    fn repeated_hash(byte: char) -> String {
        std::iter::repeat_n(byte, 64).collect()
    }

    fn activation_and_control() -> Result<
        (
            ValidatedRawCaptureActivation,
            ValidatedRt0ControlRegistration,
        ),
        Box<dyn Error>,
    > {
        let mut activation_record: RawCaptureActivation = serde_json::from_slice(include_bytes!(
            "../../../fuzz/corpus/raw_capture_activation/valid-activation"
        ))?;
        activation_record.rights.attribution_text = ATTRIBUTION.to_owned();
        activation_record.formats.compression = CAPTURE_COMPRESSION_PROFILE_V2.to_owned();
        activation_record.limits.maximum_file_count = 64;
        activation_record.limits.available_bytes = 192 * 1_024 * 1_024;
        activation_record.host.available_bytes = 192 * 1_024 * 1_024;
        activation_record
            .gate_decisions
            .iter_mut()
            .find(|decision| decision.gate == ActivationGate::G01)
            .ok_or("missing G01")?
            .evidence
            .insert(
                0,
                ActivationEvidenceReference {
                    id: "adr0065-rights-retention-policy".to_owned(),
                    sha256: repeated_hash('9'),
                },
            );
        let activation =
            verify_raw_capture_activation_bytes(&serde_json::to_vec(&activation_record)?)?;
        let record = activation.record();
        let control = prepare_rt0_control_registration(
            Rt0ControlRegistration {
                schema_version: RT0_CONTROL_REGISTRATION_SCHEMA.to_owned(),
                control_registration_id: "rt0-fr-0001-control".to_owned(),
                activation_registration_id: activation.registration_id().to_owned(),
                activation_sha256: activation.canonical_sha256().to_hex(),
                frozen_utc_unix_nanos: record.identity.frozen_utc_unix_nanos + 1,
                rights_retention_policy: record.gate_decisions[0].evidence[0].clone(),
                metrics_contract: record.operations.metrics_contract.clone(),
                logging_contract: record.operations.logging_contract.clone(),
                incident_procedure: record.operations.incident_procedure.clone(),
                revocation_procedure: record.operations.revocation_procedure.clone(),
                deletion_procedure: record.retention.deletion_procedure.clone(),
                output_root_identity_sha256: record.operations.output_root_identity_sha256.clone(),
                retention_root_identity_sha256: repeated_hash('8'),
                result_schema: RT0_RESULT_SCHEMA.to_owned(),
                metrics_schema: RT0_METRICS_SCHEMA.to_owned(),
                revocation_schema: RT0_REVOCATION_SCHEMA.to_owned(),
                deletion_registration_schema: RT0_DELETION_REGISTRATION_SCHEMA.to_owned(),
                deletion_intent_schema: RT0_DELETION_INTENT_SCHEMA.to_owned(),
                tombstone_schema: RT0_RETENTION_TOMBSTONE_SCHEMA.to_owned(),
                reader_schema: RT0_CONTROL_READER_SCHEMA.to_owned(),
                machine_result_file_name: record.operations.machine_report_file_name.clone(),
                human_result_file_name: record.operations.human_report_file_name.clone(),
                revocation_file_name: "rt0-revocation.json".to_owned(),
                result_revision_file_suffix: RT0_RESULT_REVISION_FILE_SUFFIX.to_owned(),
                deletion_registration_file_suffix: RT0_DELETION_REGISTRATION_FILE_SUFFIX.to_owned(),
                deletion_intent_file_suffix: RT0_DELETION_INTENT_FILE_SUFFIX.to_owned(),
                tombstone_file_suffix: RT0_RETENTION_TOMBSTONE_FILE_SUFFIX.to_owned(),
                maximum_artifact_bytes: u64::try_from(MAX_RT0_CONTROL_ARTIFACT_BYTES)?,
                manual_deletion_required: true,
                automatic_retry_permitted: false,
                same_activation_reuse_permitted: false,
                in_place_scope_change_permitted: false,
                provider_construction_enabled: false,
                claims: Rt0ClaimLimits::conservative(),
            },
            &activation,
        )?;
        Ok((activation, control))
    }

    fn context_and_registration() -> Result<
        (
            ValidatedRt0OrdinaryLogContext,
            ValidatedRt0OrdinaryLogSinkRegistration,
        ),
        Box<dyn Error>,
    > {
        let (activation, control) = activation_and_control()?;
        let context = prepare_rt0_ordinary_log_context(&activation, &control, 1)?;
        let registration = prepare_rt0_ordinary_log_sink_registration(
            &context,
            context.maximum_local_retention_seconds(),
        )?;
        Ok((context, registration))
    }

    #[test]
    fn preopened_sink_writes_exact_canonical_json_lines() -> Result<(), Box<dyn Error>> {
        let temporary = TempDir::new()?;
        let log_path = temporary.path().join("rt0-log.jsonl");
        let (context, registration) = context_and_registration()?;
        let sink = Rt0PreopenedLocalJsonLineSink::from_preopened_empty_file(
            File::create(&log_path)?,
            registration,
        )?;
        assert!(!sink.provider_contacted());
        assert!(!sink.automatic_upload());
        let mut emitter = Rt0OrdinaryLogEmitter::new(context.clone(), sink)?;
        let _started = emitter.emit(Rt0OrdinaryLogObservation::RunStarted)?;
        let _count = emitter.emit(Rt0OrdinaryLogObservation::Bounded {
            measure: Rt0OrdinaryLogMeasure::Records,
            value: 2,
        })?;
        let _stopped = emitter.emit(Rt0OrdinaryLogObservation::RunStopped {
            reason: Rt0StopReason::CompletedSingleRun,
        })?;
        let sink = emitter.into_sink();
        assert_eq!(sink.events_written(), 3);
        assert!(sink.bytes_written() > 3);
        drop(sink);

        let bytes = fs::read(&log_path)?;
        assert_eq!(u64::try_from(bytes.len())?, fs::metadata(&log_path)?.len());
        let text = std::str::from_utf8(&bytes)?;
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 3);
        for (index, line) in lines.iter().enumerate() {
            let event = verify_rt0_ordinary_log_event_bytes(line.as_bytes(), &context)?;
            assert_eq!(event.event_ordinal(), u64::try_from(index)? + 1);
            let value: serde_json::Value = serde_json::from_str(line)?;
            let object = value.as_object().ok_or("ordinary log was not an object")?;
            assert!(
                object
                    .keys()
                    .all(|key| RT0_ORDINARY_LOG_ALLOWED_FIELDS.contains(&key.as_str()))
            );
            assert!(!object.contains_key("message"));
            assert!(!object.contains_key("timestamp"));
            assert!(!object.contains_key("level"));
        }
        Ok(())
    }

    #[test]
    fn sink_preparation_and_io_failures_are_content_free() -> Result<(), Box<dyn Error>> {
        let temporary = TempDir::new()?;
        let nonempty_path = temporary.path().join("nonempty.jsonl");
        let mut nonempty = File::create(&nonempty_path)?;
        nonempty.write_all(b"existing")?;
        nonempty.flush()?;
        let (_, registration) = context_and_registration()?;
        let result = Rt0PreopenedLocalJsonLineSink::from_preopened_empty_file(
            nonempty,
            registration.clone(),
        );
        assert!(matches!(result, Err(Rt0LocalJsonLineSinkError::NotEmpty)));
        assert!(
            !Rt0LocalJsonLineSinkError::NotEmpty
                .to_string()
                .contains(nonempty_path.to_string_lossy().as_ref())
        );

        let read_only_path = temporary.path().join("read-only.jsonl");
        drop(File::create(&read_only_path)?);
        let sink = Rt0PreopenedLocalJsonLineSink::from_preopened_empty_file(
            File::open(&read_only_path)?,
            registration,
        )?;
        let (context, _) = context_and_registration()?;
        let mut emitter = Rt0OrdinaryLogEmitter::new(context, sink)?;
        let error = emitter
            .emit(Rt0OrdinaryLogObservation::RunStarted)
            .err()
            .ok_or("read-only sink unexpectedly accepted a write")?;
        assert!(matches!(
            error,
            eew_core::Rt0OrdinaryLogError::SinkFailure {
                category: Rt0OrdinaryLogSinkFailure::WriteFailed,
                event_ordinal: 1,
            }
        ));
        assert!(
            !error
                .to_string()
                .contains(read_only_path.to_string_lossy().as_ref())
        );
        Ok(())
    }

    #[test]
    fn sink_rejects_wrong_run_and_out_of_order_events_before_write() -> Result<(), Box<dyn Error>> {
        let temporary = TempDir::new()?;
        let (activation, control) = activation_and_control()?;
        let context_one = prepare_rt0_ordinary_log_context(&activation, &control, 1)?;
        let registration_one = prepare_rt0_ordinary_log_sink_registration(
            &context_one,
            context_one.maximum_local_retention_seconds(),
        )?;
        let context_two = prepare_rt0_ordinary_log_context(&activation, &control, 2)?;
        let registration_two = prepare_rt0_ordinary_log_sink_registration(
            &context_two,
            context_two.maximum_local_retention_seconds(),
        )?;

        let source_two_path = temporary.path().join("source-two.jsonl");
        let source_two = Rt0PreopenedLocalJsonLineSink::from_preopened_empty_file(
            File::create(&source_two_path)?,
            registration_two,
        )?;
        let mut emitter_two = Rt0OrdinaryLogEmitter::new(context_two, source_two)?;
        let other_run_event = emitter_two.emit(Rt0OrdinaryLogObservation::RunStarted)?;

        let wrong_run_path = temporary.path().join("wrong-run.jsonl");
        let mut wrong_run_sink = Rt0PreopenedLocalJsonLineSink::from_preopened_empty_file(
            File::create(&wrong_run_path)?,
            registration_one.clone(),
        )?;
        assert_eq!(
            wrong_run_sink.emit(&other_run_event),
            Err(Rt0OrdinaryLogSinkFailure::RegistrationMismatch)
        );
        assert!(wrong_run_sink.failed());
        assert_eq!(
            wrong_run_sink.emit(&other_run_event),
            Err(Rt0OrdinaryLogSinkFailure::Unavailable)
        );
        drop(wrong_run_sink);
        assert_eq!(fs::metadata(&wrong_run_path)?.len(), 0);

        let source_one_path = temporary.path().join("source-one.jsonl");
        let source_one = Rt0PreopenedLocalJsonLineSink::from_preopened_empty_file(
            File::create(&source_one_path)?,
            registration_one.clone(),
        )?;
        let mut emitter_one = Rt0OrdinaryLogEmitter::new(context_one, source_one)?;
        let _first = emitter_one.emit(Rt0OrdinaryLogObservation::RunStarted)?;
        let second = emitter_one.emit(Rt0OrdinaryLogObservation::Bounded {
            measure: Rt0OrdinaryLogMeasure::Records,
            value: 1,
        })?;

        let out_of_order_path = temporary.path().join("out-of-order.jsonl");
        let mut out_of_order_sink = Rt0PreopenedLocalJsonLineSink::from_preopened_empty_file(
            File::create(&out_of_order_path)?,
            registration_one,
        )?;
        assert_eq!(
            out_of_order_sink.emit(&second),
            Err(Rt0OrdinaryLogSinkFailure::SequenceMismatch)
        );
        assert!(out_of_order_sink.failed());
        drop(out_of_order_sink);
        assert_eq!(fs::metadata(&out_of_order_path)?.len(), 0);
        Ok(())
    }
}
