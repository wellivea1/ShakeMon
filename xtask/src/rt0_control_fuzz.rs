use std::sync::OnceLock;

use eew_capture::CAPTURE_COMPRESSION_PROFILE_V2;
use eew_core::{
    ActivationEvidenceReference, ActivationGate, RT0_CONTROL_READER_SCHEMA,
    RT0_CONTROL_REGISTRATION_SCHEMA, RT0_DELETION_INTENT_FILE_SUFFIX, RT0_DELETION_INTENT_SCHEMA,
    RT0_DELETION_REGISTRATION_FILE_SUFFIX, RT0_DELETION_REGISTRATION_SCHEMA, RT0_METRICS_SCHEMA,
    RT0_REFERENCE_CLOCK_PROFILE_SCHEMA, RT0_REFERENCE_HOST_OBSERVATION_SCHEMA,
    RT0_REFERENCE_HOST_PROBE_RESULT_SCHEMA, RT0_REFERENCE_HOST_PROFILE_SCHEMA,
    RT0_REFERENCE_HOST_ROLE_IDS, RT0_RESULT_REVISION_FILE_SUFFIX, RT0_RESULT_SCHEMA,
    RT0_RETENTION_TOMBSTONE_FILE_SUFFIX, RT0_RETENTION_TOMBSTONE_SCHEMA, RT0_REVOCATION_SCHEMA,
    RT0_WINDOWS_HOST_VERIFICATION_OBSERVATION_SCHEMA,
    RT0_WINDOWS_HOST_VERIFICATION_REGISTRATION_SCHEMA, RT0_WINDOWS_HOST_VERIFICATION_RESULT_SCHEMA,
    RawCaptureActivation, Rt0ClaimLimits, Rt0ClockMonitorStatus, Rt0ContactAccounting,
    Rt0ControlRegistration, Rt0DeletionDeadlineState, Rt0DeletionIntent, Rt0DeletionOutcome,
    Rt0DeletionOutcomeDisposition, Rt0DeletionReason, Rt0DeletionRegistration,
    Rt0OrdinaryLogEmitter, Rt0OrdinaryLogObservation, Rt0OrdinaryLogSink,
    Rt0OrdinaryLogSinkFailure, Rt0RawObjectKind, Rt0RawObjectReference,
    Rt0ReferenceClockObservation, Rt0ReferenceClockProfile, Rt0ReferenceHostObservation,
    Rt0ReferenceHostProbeDisposition, Rt0ReferenceHostProbeResult, Rt0ReferenceHostProfile,
    Rt0ReferenceRootObservation, Rt0ReferenceRootProfile, Rt0ReferenceStorageRoot, Rt0Result,
    Rt0ResultStatus, Rt0RetentionTombstone, Rt0Revocation, Rt0RevocationActorRole, Rt0StopReason,
    Rt0WindowsAclVerificationBackend, Rt0WindowsBackupInventoryBackend,
    Rt0WindowsClockMonitorBackend, Rt0WindowsDirectoryFlushBackend,
    Rt0WindowsHostVerificationDisposition, Rt0WindowsHostVerificationObservation,
    Rt0WindowsHostVerificationRegistration, Rt0WindowsHostVerificationResult,
    Rt0WindowsHostVerificationVerdict, Rt0WindowsIndexingBackend, Rt0WindowsSyncInventoryBackend,
    ValidatedRawCaptureActivation, ValidatedRt0ControlRegistration, ValidatedRt0DeletionIntent,
    ValidatedRt0DeletionRegistration, ValidatedRt0OrdinaryLogContext, ValidatedRt0OrdinaryLogEvent,
    ValidatedRt0OrdinaryLogSinkRegistration, ValidatedRt0ReferenceClockProfile,
    ValidatedRt0ReferenceHostObservation, ValidatedRt0ReferenceHostProbeResult,
    ValidatedRt0ReferenceHostProfile, ValidatedRt0Result, ValidatedRt0RetentionTombstone,
    ValidatedRt0Revocation, ValidatedRt0WindowsHostVerificationObservation,
    ValidatedRt0WindowsHostVerificationRegistration, ValidatedRt0WindowsHostVerificationResult,
    assess_rt0_reference_host, assess_rt0_windows_host_verification,
    prepare_rt0_control_registration, prepare_rt0_deletion_intent,
    prepare_rt0_deletion_registration, prepare_rt0_ordinary_log_context,
    prepare_rt0_ordinary_log_sink_registration, prepare_rt0_reference_clock_profile,
    prepare_rt0_reference_host_observation, prepare_rt0_reference_host_probe_result,
    prepare_rt0_reference_host_profile, prepare_rt0_result, prepare_rt0_retention_tombstone,
    prepare_rt0_revocation, prepare_rt0_windows_host_verification_observation,
    prepare_rt0_windows_host_verification_registration,
    prepare_rt0_windows_host_verification_result, rt0_raw_inventory_sha256,
    verify_raw_capture_activation_bytes, verify_rt0_control_registration_bytes,
    verify_rt0_deletion_intent_bytes, verify_rt0_deletion_registration_bytes,
    verify_rt0_ordinary_log_event_bytes, verify_rt0_reference_clock_profile_bytes,
    verify_rt0_reference_host_observation_bytes, verify_rt0_reference_host_probe_result_bytes,
    verify_rt0_reference_host_profile_bytes, verify_rt0_result_bytes,
    verify_rt0_retention_tombstone_bytes, verify_rt0_revocation_bytes,
    verify_rt0_windows_host_verification_observation_bytes,
    verify_rt0_windows_host_verification_registration_bytes,
    verify_rt0_windows_host_verification_result_bytes,
};

const MAX_DECODED_SEED_BYTES: usize = 256 * 1024 + 1;
const ATTRIBUTION: &str =
    "Data source: EPOS-France FR network, DOI 10.15778/RESIF.FR, licensed CC BY 4.0.";

struct FuzzContext {
    activation: ValidatedRawCaptureActivation,
    control: ValidatedRt0ControlRegistration,
    result: ValidatedRt0Result,
    revocation: ValidatedRt0Revocation,
    deletion: ValidatedRt0DeletionRegistration,
    intent: ValidatedRt0DeletionIntent,
    tombstone: ValidatedRt0RetentionTombstone,
    successor: ValidatedRt0Result,
    host_profile: ValidatedRt0ReferenceHostProfile,
    clock_profile: ValidatedRt0ReferenceClockProfile,
    host_observation: ValidatedRt0ReferenceHostObservation,
    host_probe_result: ValidatedRt0ReferenceHostProbeResult,
    host_verification_registration: ValidatedRt0WindowsHostVerificationRegistration,
    host_verification_observation: ValidatedRt0WindowsHostVerificationObservation,
    host_verification_result: ValidatedRt0WindowsHostVerificationResult,
    ordinary_log_context: ValidatedRt0OrdinaryLogContext,
    ordinary_log_event: ValidatedRt0OrdinaryLogEvent,
}

struct NullOrdinaryLogSink {
    registration: ValidatedRt0OrdinaryLogSinkRegistration,
}

impl Rt0OrdinaryLogSink for NullOrdinaryLogSink {
    fn registration(&self) -> &ValidatedRt0OrdinaryLogSinkRegistration {
        &self.registration
    }

    fn emit(
        &mut self,
        _event: &ValidatedRt0OrdinaryLogEvent,
    ) -> Result<(), Rt0OrdinaryLogSinkFailure> {
        Ok(())
    }
}

pub(crate) fn exercise_fuzz_input(data: &[u8]) {
    let data = trim_one_line_ending(data);
    exercise_case(data);
    if let Some(decoded) = decode_compact_seed(data) {
        exercise_case(&decoded);
    }
}

fn exercise_case(data: &[u8]) {
    let Some((&mode, bytes)) = data.split_first() else {
        return;
    };
    let Some(context) = fuzz_context() else {
        return;
    };
    match mode % 15 {
        0 => {
            let _result = verify_rt0_control_registration_bytes(bytes, &context.activation);
        }
        1 => {
            let _result = verify_rt0_result_bytes(
                bytes,
                &context.activation,
                &context.control,
                None,
                None,
                None,
            );
        }
        2 => {
            let _result = verify_rt0_revocation_bytes(
                bytes,
                &context.activation,
                &context.control,
                &context.result,
            );
        }
        3 => {
            let _result = verify_rt0_deletion_registration_bytes(
                bytes,
                &context.activation,
                &context.control,
                &context.result,
                &context.revocation,
                None,
            );
        }
        4 => {
            let _result = verify_rt0_deletion_intent_bytes(
                bytes,
                &context.activation,
                &context.control,
                &context.deletion,
            );
        }
        5 => {
            let _result = verify_rt0_retention_tombstone_bytes(
                bytes,
                &context.activation,
                &context.control,
                &context.deletion,
                &context.intent,
                &context.result,
            );
        }
        6 => {
            let _result = verify_rt0_result_bytes(
                bytes,
                &context.activation,
                &context.control,
                Some(&context.result),
                Some(&context.revocation),
                Some(&context.tombstone),
            );
        }
        7 => {
            let _result = verify_rt0_reference_host_profile_bytes(bytes);
        }
        8 => {
            let _result = verify_rt0_reference_clock_profile_bytes(bytes);
        }
        9 => {
            let _result = verify_rt0_reference_host_observation_bytes(
                bytes,
                &context.host_profile,
                &context.clock_profile,
            );
        }
        10 => {
            let _result = verify_rt0_reference_host_probe_result_bytes(bytes);
        }
        11 => {
            let _result = verify_rt0_windows_host_verification_registration_bytes(
                bytes,
                &context.host_probe_result,
            );
        }
        12 => {
            let _result = verify_rt0_windows_host_verification_observation_bytes(
                bytes,
                &context.host_verification_registration,
            );
        }
        13 => {
            let _result = verify_rt0_windows_host_verification_result_bytes(
                bytes,
                &context.host_verification_registration,
            );
        }
        _ => {
            let _result = verify_rt0_ordinary_log_event_bytes(bytes, &context.ordinary_log_context);
        }
    }
}

fn decode_compact_seed(data: &[u8]) -> Option<Vec<u8>> {
    let context = fuzz_context()?;
    let (mode, bytes) = match data {
        b"valid-control" => (0, context.control.canonical_bytes()),
        b"valid-result" => (1, context.result.canonical_bytes()),
        b"valid-revocation" => (2, context.revocation.canonical_bytes()),
        b"valid-deletion-registration" => (3, context.deletion.canonical_bytes()),
        b"valid-deletion-intent" => (4, context.intent.canonical_bytes()),
        b"valid-tombstone" => (5, context.tombstone.canonical_bytes()),
        b"valid-successor" => (6, context.successor.canonical_bytes()),
        b"valid-reference-host-profile" => (7, context.host_profile.canonical_bytes()),
        b"valid-reference-clock-profile" => (8, context.clock_profile.canonical_bytes()),
        b"valid-reference-host-observation" => (9, context.host_observation.canonical_bytes()),
        b"valid-reference-host-probe-result" => (10, context.host_probe_result.canonical_bytes()),
        b"valid-windows-host-verification-registration" => {
            (11, context.host_verification_registration.canonical_bytes())
        }
        b"valid-windows-host-verification-observation" => {
            (12, context.host_verification_observation.canonical_bytes())
        }
        b"valid-windows-host-verification-result" => {
            (13, context.host_verification_result.canonical_bytes())
        }
        b"valid-ordinary-log" => (14, context.ordinary_log_event.canonical_bytes()),
        _ => return decode_repeat_seed(data),
    };
    let mut decoded = Vec::with_capacity(bytes.len() + 1);
    decoded.push(mode);
    decoded.extend_from_slice(bytes);
    Some(decoded)
}

fn decode_repeat_seed(data: &[u8]) -> Option<Vec<u8>> {
    let text = std::str::from_utf8(data.strip_prefix(b"repeat:")?).ok()?;
    let mut fields = text.split(':');
    let mode = fields.next()?.parse::<u8>().ok()?;
    let byte = fields.next()?.parse::<u8>().ok()?;
    let count = fields.next()?.parse::<usize>().ok()?;
    if fields.next().is_some() || count > MAX_DECODED_SEED_BYTES {
        return None;
    }
    let mut decoded = vec![byte; count + 1];
    decoded[0] = mode;
    Some(decoded)
}

fn fuzz_context() -> Option<&'static FuzzContext> {
    static CONTEXT: OnceLock<Option<FuzzContext>> = OnceLock::new();
    CONTEXT.get_or_init(build_context).as_ref()
}

#[cfg(test)]
pub(crate) fn windows_host_baseline_fixture() -> Option<ValidatedRt0ReferenceHostProbeResult> {
    fuzz_context().map(|context| context.host_probe_result.clone())
}

fn build_context() -> Option<FuzzContext> {
    let mut activation_record: RawCaptureActivation = serde_json::from_slice(include_bytes!(
        "../../fuzz/corpus/raw_capture_activation/valid-activation"
    ))
    .ok()?;
    activation_record.rights.attribution_text = ATTRIBUTION.to_owned();
    activation_record.formats.compression = CAPTURE_COMPRESSION_PROFILE_V2.to_owned();
    activation_record.limits.maximum_file_count = 64;
    activation_record.limits.available_bytes = 192 * 1024 * 1024;
    activation_record.host.available_bytes = 192 * 1024 * 1024;
    activation_record
        .gate_decisions
        .iter_mut()
        .find(|decision| decision.gate == ActivationGate::G01)?
        .evidence
        .insert(
            0,
            ActivationEvidenceReference {
                id: "adr0065-rights-retention-policy".to_owned(),
                sha256: repeated_hash('9'),
            },
        );
    let activation =
        verify_raw_capture_activation_bytes(&serde_json::to_vec(&activation_record).ok()?).ok()?;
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
            maximum_artifact_bytes: (256 * 1024) as u64,
            manual_deletion_required: true,
            automatic_retry_permitted: false,
            same_activation_reuse_permitted: false,
            in_place_scope_change_permitted: false,
            provider_construction_enabled: false,
            claims: Rt0ClaimLimits::conservative(),
        },
        &activation,
    )
    .ok()?;

    let raw_objects = raw_objects();
    let mut metrics = eew_core::Rt0Metrics::zeroed(1_800_000_000_000_001_100, 2);
    for metric in &mut metrics.counters {
        metric.value = match metric.id.as_str() {
            "accepted_records" | "complete_frames" | "forwarded_records" | "persisted_records"
            | "sessions" | "verified_records" => 1,
            "connection_attempts" => 1,
            "finalized_files" => 2,
            "original_payload_bytes" => 10,
            "requested_streams" => 3,
            _ => 0,
        };
    }
    for metric in &mut metrics.scalars {
        metric.value = match metric.id.as_str() {
            "actual_start_utc_unix_nanos" => Some(1_800_000_000_000_000_100),
            "actual_stop_utc_unix_nanos" => Some(1_800_000_000_000_001_100),
            "maximum_observed_queue_depth" => Some(1),
            "minimum_observed_free_bytes" => Some(192 * 1024 * 1024),
            "monotonic_run_duration_nanos" => Some(1_000),
            "raw_objects_remaining_at_report" => Some(2),
            _ => None,
        };
    }
    let result = prepare_rt0_result(
        Rt0Result {
            schema_version: RT0_RESULT_SCHEMA.to_owned(),
            revision: 1,
            previous_result_sha256: None,
            activation_registration_id: activation.registration_id().to_owned(),
            activation_sha256: activation.canonical_sha256().to_hex(),
            control_registration_id: control.record().control_registration_id.clone(),
            control_registration_sha256: control.canonical_sha256().to_hex(),
            run_id: "rt0-fr-run-0001".to_owned(),
            status: Rt0ResultStatus::CompletedBounded,
            stop_reason: Rt0StopReason::CompletedSingleRun,
            metrics,
            contact: Rt0ContactAccounting {
                provider_contacted: true,
                connection_attempted: true,
                info_command_sent: true,
                data_command_sent: true,
                waveform_payload_requested: true,
                waveform_payload_received: true,
                credential_used_or_transmitted: false,
            },
            evidence: vec![ActivationEvidenceReference {
                id: "terminal-cross-check".to_owned(),
                sha256: repeated_hash('c'),
            }],
            raw_objects: raw_objects.clone(),
            revocation_sha256: None,
            retention_tombstone_sha256: None,
            attribution_text: ATTRIBUTION.to_owned(),
            claims: Rt0ClaimLimits::conservative(),
        },
        &activation,
        &control,
        None,
        None,
        None,
    )
    .ok()?;
    let revocation = prepare_rt0_revocation(
        Rt0Revocation {
            schema_version: RT0_REVOCATION_SCHEMA.to_owned(),
            activation_registration_id: activation.registration_id().to_owned(),
            activation_sha256: activation.canonical_sha256().to_hex(),
            control_registration_id: control.record().control_registration_id.clone(),
            control_registration_sha256: control.canonical_sha256().to_hex(),
            result_sha256: result.canonical_sha256().to_hex(),
            actor_role: Rt0RevocationActorRole::OperationsOwner,
            actor_named_identity: activation.record().operations.stop_owner.clone(),
            effective_utc_unix_nanos: 1_800_000_000_000_001_101,
            reason: Rt0StopReason::CompletedSingleRun,
            last_durable_event_sha256: Some(repeated_hash('d')),
            last_durable_record_sha256: Some(repeated_hash('e')),
            automatic_retry_permitted: false,
            same_activation_reuse_permitted: false,
            new_contact_requires_new_activation_and_all_approvals: true,
            claims: Rt0ClaimLimits::conservative(),
        },
        &activation,
        &control,
        &result,
    )
    .ok()?;
    let deletion = prepare_rt0_deletion_registration(
        Rt0DeletionRegistration {
            schema_version: RT0_DELETION_REGISTRATION_SCHEMA.to_owned(),
            deletion_registration_id: "rt0-fr-delete-0001".to_owned(),
            attempt_ordinal: 1,
            previous_tombstone_sha256: None,
            activation_registration_id: activation.registration_id().to_owned(),
            activation_sha256: activation.canonical_sha256().to_hex(),
            control_registration_id: control.record().control_registration_id.clone(),
            control_registration_sha256: control.canonical_sha256().to_hex(),
            result_sha256: result.canonical_sha256().to_hex(),
            revocation_sha256: revocation.canonical_sha256().to_hex(),
            registered_utc_unix_nanos: activation
                .record()
                .retention
                .retention_expiry_utc_unix_nanos,
            operations_actor_named_identity: activation.record().operations.stop_owner.clone(),
            data_provenance_actor_named_identity: activation
                .record()
                .identity
                .reviews
                .data_provenance
                .reviewer
                .clone(),
            reason: Rt0DeletionReason::ExpiryReached,
            deadline_state: Rt0DeletionDeadlineState::OnTime,
            early_deletion_approval: None,
            retention_expiry_utc_unix_nanos: activation
                .record()
                .retention
                .retention_expiry_utc_unix_nanos,
            deletion_deadline_utc_unix_nanos: activation
                .record()
                .retention
                .deletion_deadline_utc_unix_nanos,
            capture_root_identity_sha256: activation
                .record()
                .host
                .capture_root_identity_sha256
                .clone(),
            ledger_root_identity_sha256: activation
                .record()
                .host
                .ledger_root_identity_sha256
                .clone(),
            output_root_identity_sha256: activation
                .record()
                .operations
                .output_root_identity_sha256
                .clone(),
            retention_root_identity_sha256: control.record().retention_root_identity_sha256.clone(),
            raw_inventory: raw_objects.clone(),
            raw_inventory_sha256: rt0_raw_inventory_sha256(&raw_objects).ok()?,
            automatic_deletion: false,
            secure_erasure_claimed: false,
            claims: Rt0ClaimLimits::conservative(),
        },
        &activation,
        &control,
        &result,
        &revocation,
        None,
    )
    .ok()?;
    let intent = prepare_rt0_deletion_intent(
        Rt0DeletionIntent {
            schema_version: RT0_DELETION_INTENT_SCHEMA.to_owned(),
            deletion_registration_id: deletion.record().deletion_registration_id.clone(),
            deletion_attempt_ordinal: deletion.record().attempt_ordinal,
            deletion_registration_sha256: deletion.canonical_sha256().to_hex(),
            activation_registration_id: activation.registration_id().to_owned(),
            activation_sha256: activation.canonical_sha256().to_hex(),
            control_registration_id: control.record().control_registration_id.clone(),
            control_registration_sha256: control.canonical_sha256().to_hex(),
            created_utc_unix_nanos: deletion.record().registered_utc_unix_nanos + 1,
            operations_actor_named_identity: deletion
                .record()
                .operations_actor_named_identity
                .clone(),
            data_provenance_actor_named_identity: deletion
                .record()
                .data_provenance_actor_named_identity
                .clone(),
            raw_inventory: raw_objects.clone(),
            raw_inventory_sha256: deletion.record().raw_inventory_sha256.clone(),
            destructive_operation_started: false,
            claims: Rt0ClaimLimits::conservative(),
        },
        &activation,
        &control,
        &deletion,
    )
    .ok()?;
    let tombstone = prepare_rt0_retention_tombstone(
        Rt0RetentionTombstone {
            schema_version: RT0_RETENTION_TOMBSTONE_SCHEMA.to_owned(),
            deletion_registration_id: deletion.record().deletion_registration_id.clone(),
            deletion_attempt_ordinal: deletion.record().attempt_ordinal,
            deletion_registration_sha256: deletion.canonical_sha256().to_hex(),
            deletion_intent_sha256: intent.canonical_sha256().to_hex(),
            activation_registration_id: activation.registration_id().to_owned(),
            activation_sha256: activation.canonical_sha256().to_hex(),
            control_registration_id: control.record().control_registration_id.clone(),
            control_registration_sha256: control.canonical_sha256().to_hex(),
            finalized_utc_unix_nanos: intent.record().created_utc_unix_nanos + 1,
            operations_actor_named_identity: deletion
                .record()
                .operations_actor_named_identity
                .clone(),
            data_provenance_actor_named_identity: deletion
                .record()
                .data_provenance_actor_named_identity
                .clone(),
            reason: Rt0DeletionReason::ExpiryReached,
            outcomes: raw_objects
                .into_iter()
                .map(|object| Rt0DeletionOutcome {
                    object,
                    disposition: Rt0DeletionOutcomeDisposition::Deleted,
                })
                .collect(),
            raw_objects_remaining: 0,
            incident_required: false,
            new_deletion_registration_required: false,
            secure_erasure_claimed: false,
            prior_result_sha256: result.canonical_sha256().to_hex(),
            claims: Rt0ClaimLimits::conservative(),
        },
        &activation,
        &control,
        &deletion,
        &intent,
        &result,
    )
    .ok()?;
    let mut successor_record = result.record().clone();
    successor_record.revision = 2;
    successor_record.previous_result_sha256 = Some(result.canonical_sha256().to_hex());
    successor_record.revocation_sha256 = Some(revocation.canonical_sha256().to_hex());
    successor_record.retention_tombstone_sha256 = Some(tombstone.canonical_sha256().to_hex());
    successor_record
        .metrics
        .scalars
        .iter_mut()
        .find(|metric| metric.id == "raw_objects_remaining_at_report")?
        .value = Some(0);
    let successor = prepare_rt0_result(
        successor_record,
        &activation,
        &control,
        Some(&result),
        Some(&revocation),
        Some(&tombstone),
    )
    .ok()?;
    let host_probe_run_id = "rt0-fuzz-probe-0001";
    let host_probe_started_utc_unix_nanos = activation.record().identity.frozen_utc_unix_nanos - 2;
    let host_probe_first_utc_unix_nanos = activation.record().identity.frozen_utc_unix_nanos - 1;
    let root_profiles: Vec<_> = [
        (
            Rt0ReferenceStorageRoot::Raw,
            activation
                .record()
                .host
                .capture_root_identity_sha256
                .clone(),
        ),
        (
            Rt0ReferenceStorageRoot::Ledger,
            activation.record().host.ledger_root_identity_sha256.clone(),
        ),
        (
            Rt0ReferenceStorageRoot::Output,
            activation
                .record()
                .operations
                .output_root_identity_sha256
                .clone(),
        ),
        (
            Rt0ReferenceStorageRoot::Retention,
            control.record().retention_root_identity_sha256.clone(),
        ),
    ]
    .into_iter()
    .enumerate()
    .map(
        |(index, (root, root_identity_sha256))| Rt0ReferenceRootProfile {
            root,
            root_identity_sha256,
            acl_descriptor_sha256: format!("{:064x}", 0x100 + index),
            acl_owner_identity_sha256: format!("{:064x}", 0x200 + index),
            inheritance_protected: false,
            least_privilege_verified: false,
            required_access_verified: true,
            authorized_readers_verified: false,
            unexpected_read_principal_count: 1,
            unexpected_write_principal_count: 1,
        },
    )
    .collect();
    let host_profile = prepare_rt0_reference_host_profile(Rt0ReferenceHostProfile {
        schema_version: RT0_REFERENCE_HOST_PROFILE_SCHEMA.to_owned(),
        profile_id: format!("{host_probe_run_id}-host"),
        frozen_utc_unix_nanos: host_probe_first_utc_unix_nanos,
        probe_implementation_sha256: repeated_hash('4'),
        operating_system: activation.record().host.operating_system.clone(),
        architecture: activation.record().host.architecture.clone(),
        filesystem: activation.record().host.filesystem.clone(),
        mount_options_sha256: activation.record().host.mount_options_sha256.clone(),
        storage_device_identity_sha256: activation
            .record()
            .host
            .storage_device_identity_sha256
            .clone(),
        runtime_role_id: RT0_REFERENCE_HOST_ROLE_IDS[0].to_owned(),
        runtime_identity_sha256: repeated_hash('5'),
        logical_cpu_count: activation.record().host.logical_cpu_count,
        ram_bytes: activation.record().host.ram_bytes,
        volume_total_bytes: 1024 * 1024 * 1024,
        allocation_unit_bytes: 4_096,
        roots: root_profiles,
        authorized_reader_role_ids: RT0_REFERENCE_HOST_ROLE_IDS
            .iter()
            .map(|value| (*value).to_owned())
            .collect(),
        maximum_finalized_bytes: 96 * 1024 * 1024,
        maximum_staging_bytes: 32 * 1024 * 1024,
        reserved_operator_bytes: 64 * 1024 * 1024,
        warning_free_bytes: 192 * 1024 * 1024,
        stop_free_bytes: 96 * 1024 * 1024,
        required_available_bytes: 192 * 1024 * 1024,
        local_fixed_storage: true,
        root_paths_are_non_repository: true,
        root_paths_are_non_sync: false,
        root_paths_are_pairwise_distinct: true,
        reparse_points_absent: true,
        directory_sync_supported: false,
        hard_link_count_supported: true,
        no_clobber_supported: true,
        backup_disabled: false,
        indexing_disabled: false,
        claims: Rt0ClaimLimits::conservative(),
    })
    .ok()?;
    let clock_profile = prepare_rt0_reference_clock_profile(Rt0ReferenceClockProfile {
        schema_version: RT0_REFERENCE_CLOCK_PROFILE_SCHEMA.to_owned(),
        profile_id: format!("{host_probe_run_id}-clock"),
        frozen_utc_unix_nanos: host_probe_started_utc_unix_nanos,
        probe_implementation_sha256: repeated_hash('4'),
        utc_source: activation.record().clock.utc_source.clone(),
        monotonic_source: activation.record().clock.monotonic_source.clone(),
        monitor_backend: "injected-fuzz-clock".to_owned(),
        valid_offset_max_micros: activation.record().clock.valid_offset_max_micros,
        degraded_offset_max_micros: activation.record().clock.degraded_offset_max_micros,
        stop_offset_micros: activation.record().clock.stop_offset_micros,
        uncertainty_max_micros: activation.record().clock.uncertainty_max_micros,
        monitor_interval_millis: activation.record().clock.monitor_interval_millis,
        holdover_max_millis: activation.record().clock.holdover_max_millis,
        maximum_observation_gap_millis: 2_000,
        maximum_cross_domain_delta_micros: 100,
        stop_on_monitor_loss: true,
        stop_on_sleep_resume: true,
        claims: Rt0ClaimLimits::conservative(),
    })
    .ok()?;
    let host_observation = prepare_rt0_reference_host_observation(
        Rt0ReferenceHostObservation {
            schema_version: RT0_REFERENCE_HOST_OBSERVATION_SCHEMA.to_owned(),
            observation_id: format!("{host_probe_run_id}-observation-1"),
            host_profile_sha256: host_profile.canonical_sha256().to_hex(),
            clock_profile_sha256: clock_profile.canonical_sha256().to_hex(),
            probe_implementation_sha256: repeated_hash('4'),
            probe_evidence_sha256: repeated_hash('6'),
            sequence: 1,
            observed_utc_unix_nanos: host_probe_first_utc_unix_nanos,
            observed_monotonic_nanos: 1,
            operating_system: host_profile.record().operating_system.clone(),
            architecture: host_profile.record().architecture.clone(),
            filesystem: host_profile.record().filesystem.clone(),
            mount_options_sha256: host_profile.record().mount_options_sha256.clone(),
            storage_device_identity_sha256: host_profile
                .record()
                .storage_device_identity_sha256
                .clone(),
            runtime_identity_sha256: host_profile.record().runtime_identity_sha256.clone(),
            logical_cpu_count: host_profile.record().logical_cpu_count,
            ram_bytes: host_profile.record().ram_bytes,
            volume_total_bytes: host_profile.record().volume_total_bytes,
            allocation_unit_bytes: host_profile.record().allocation_unit_bytes,
            available_bytes: host_profile.record().required_available_bytes,
            roots: host_profile
                .record()
                .roots
                .iter()
                .map(|value| Rt0ReferenceRootObservation {
                    root: value.root,
                    root_identity_sha256: value.root_identity_sha256.clone(),
                    acl_descriptor_sha256: value.acl_descriptor_sha256.clone(),
                    acl_owner_identity_sha256: value.acl_owner_identity_sha256.clone(),
                    inheritance_protected: value.inheritance_protected,
                    least_privilege_verified: value.least_privilege_verified,
                    required_access_verified: value.required_access_verified,
                    authorized_readers_verified: value.authorized_readers_verified,
                    unexpected_read_principal_count: value.unexpected_read_principal_count,
                    unexpected_write_principal_count: value.unexpected_write_principal_count,
                })
                .collect(),
            local_fixed_storage: true,
            root_paths_are_non_repository: true,
            root_paths_are_non_sync: false,
            root_paths_are_pairwise_distinct: true,
            reparse_points_absent: true,
            directory_sync_supported: false,
            hard_link_count_supported: true,
            no_clobber_supported: true,
            backup_disabled: false,
            indexing_disabled: false,
            filesystem_quiescent: true,
            probe_failure: Some(eew_core::Rt0ReferenceHostProbeFailure::ClockFactsUnavailable),
            clock: Rt0ReferenceClockObservation {
                status: Rt0ClockMonitorStatus::Unavailable,
                utc_source: clock_profile.record().utc_source.clone(),
                monotonic_source: clock_profile.record().monotonic_source.clone(),
                offset_micros: None,
                uncertainty_micros: None,
                last_success_age_millis: None,
                sleep_resume_generation: 1,
                sleep_resume_observed: false,
            },
            claims: Rt0ClaimLimits::conservative(),
        },
        &host_profile,
        &clock_profile,
    )
    .ok()?;
    let mut second_host_observation_record = host_observation.record().clone();
    second_host_observation_record.observation_id = format!("{host_probe_run_id}-observation-2");
    second_host_observation_record.sequence = 2;
    second_host_observation_record.observed_utc_unix_nanos = second_host_observation_record
        .observed_utc_unix_nanos
        .checked_add(1)?;
    second_host_observation_record.observed_monotonic_nanos = second_host_observation_record
        .observed_monotonic_nanos
        .checked_add(1)?;
    let second_host_observation = prepare_rt0_reference_host_observation(
        second_host_observation_record,
        &host_profile,
        &clock_profile,
    )
    .ok()?;
    let host_probe_assessment = assess_rt0_reference_host(
        &host_profile,
        &clock_profile,
        &[host_observation.clone(), second_host_observation.clone()],
    )
    .ok()?;
    let host_probe_result = prepare_rt0_reference_host_probe_result(Rt0ReferenceHostProbeResult {
        schema_version: RT0_REFERENCE_HOST_PROBE_RESULT_SCHEMA.to_owned(),
        run_id: host_probe_run_id.to_owned(),
        source_commit: "1".repeat(40),
        source_tree: "2".repeat(40),
        executable_sha256: repeated_hash('4'),
        script_sha256: repeated_hash('7'),
        started_utc_unix_nanos: host_probe_started_utc_unix_nanos,
        ended_utc_unix_nanos: second_host_observation.record().observed_utc_unix_nanos,
        private_evidence_sha256: repeated_hash('8'),
        private_evidence_bytes: 1,
        private_evidence_retained_outside_repository: true,
        host_profile_sha256: host_profile.canonical_sha256().to_hex(),
        clock_profile_sha256: clock_profile.canonical_sha256().to_hex(),
        observation_sha256: vec![
            host_observation.canonical_sha256().to_hex(),
            second_host_observation.canonical_sha256().to_hex(),
        ],
        host_profile: host_profile.record().clone(),
        clock_profile: clock_profile.record().clone(),
        observations: vec![
            host_observation.record().clone(),
            second_host_observation.record().clone(),
        ],
        assessment: host_probe_assessment,
        disposition: Rt0ReferenceHostProbeDisposition::CompleteNoGo,
        reference_host_boundary_prepared: false,
        provider_contacted: false,
        actual_reference_host_qualified: false,
        claims: Rt0ClaimLimits::conservative(),
    })
    .ok()?;
    let verification_frozen_utc_unix_nanos = host_probe_result
        .record()
        .ended_utc_unix_nanos
        .checked_add(1)?;
    let host_verification_registration = prepare_rt0_windows_host_verification_registration(
        Rt0WindowsHostVerificationRegistration {
            schema_version: RT0_WINDOWS_HOST_VERIFICATION_REGISTRATION_SCHEMA.to_owned(),
            registration_id: "rt0-windows-host-verification-fuzz-0001".to_owned(),
            frozen_utc_unix_nanos: verification_frozen_utc_unix_nanos,
            baseline_probe_result_sha256: host_probe_result.canonical_sha256().to_hex(),
            baseline_run_id: host_probe_result.record().run_id.clone(),
            baseline_source_commit: host_probe_result.record().source_commit.clone(),
            baseline_source_tree: host_probe_result.record().source_tree.clone(),
            baseline_private_evidence_sha256: host_probe_result
                .record()
                .private_evidence_sha256
                .clone(),
            baseline_host_profile_sha256: host_probe_result.record().host_profile_sha256.clone(),
            baseline_clock_profile_sha256: host_probe_result.record().clock_profile_sha256.clone(),
            baseline_observation_chain_sha256: host_probe_result
                .record()
                .assessment
                .observation_chain_sha256
                .clone(),
            baseline_reasons: host_probe_result.record().assessment.reasons.clone(),
            target_source_commit: "3".repeat(40),
            target_source_tree: "4".repeat(40),
            verifier_implementation_sha256: repeated_hash('9'),
            remediation_plan_sha256: repeated_hash('1'),
            rollback_plan_sha256: repeated_hash('2'),
            directory_flush_backend:
                Rt0WindowsDirectoryFlushBackend::Win32GenericWriteFlushFileBuffersV1,
            sync_inventory_backend: Rt0WindowsSyncInventoryBackend::CloudFilesAndProtectedPolicyV1,
            sync_policy_sha256: repeated_hash('a'),
            backup_inventory_backend:
                Rt0WindowsBackupInventoryBackend::ProtectedOwnedBackupInventoryV1,
            backup_policy_sha256: repeated_hash('b'),
            indexing_backend: Rt0WindowsIndexingBackend::NotContentIndexedAttributeV1,
            acl_verification_backend:
                Rt0WindowsAclVerificationBackend::ProtectedExplicitAllowlistV1,
            acl_policy_sha256: repeated_hash('c'),
            clock_monitor_backend: Rt0WindowsClockMonitorBackend::StructuredExternalMonitorV1,
            clock_monitor_backend_id: "eew.windows-structured-clock-monitor/1".to_owned(),
            clock_monitor_policy_sha256: repeated_hash('d'),
            utc_source: host_probe_result.record().clock_profile.utc_source.clone(),
            monotonic_source: host_probe_result
                .record()
                .clock_profile
                .monotonic_source
                .clone(),
            valid_offset_max_micros: host_probe_result
                .record()
                .clock_profile
                .valid_offset_max_micros,
            uncertainty_max_micros: host_probe_result
                .record()
                .clock_profile
                .uncertainty_max_micros,
            holdover_max_millis: host_probe_result.record().clock_profile.holdover_max_millis,
            maximum_observation_gap_millis: host_probe_result
                .record()
                .clock_profile
                .maximum_observation_gap_millis,
            maximum_cross_domain_delta_micros: host_probe_result
                .record()
                .clock_profile
                .maximum_cross_domain_delta_micros,
            required_observations: 2,
            automatic_mutation_authorized: false,
            network_contact_authorized: false,
            provider_contact_authorized: false,
            claims: Rt0ClaimLimits::conservative(),
        },
        &host_probe_result,
    )
    .ok()?;
    let host_verification_observation = prepare_rt0_windows_host_verification_observation(
        Rt0WindowsHostVerificationObservation {
            schema_version: RT0_WINDOWS_HOST_VERIFICATION_OBSERVATION_SCHEMA.to_owned(),
            observation_id: "rt0-windows-host-verification-fuzz-observation-1".to_owned(),
            registration_sha256: host_verification_registration.canonical_sha256().to_hex(),
            verifier_implementation_sha256: host_verification_registration
                .record()
                .verifier_implementation_sha256
                .clone(),
            protected_observation_sha256: repeated_hash('e'),
            change_record_sha256: repeated_hash('3'),
            sequence: 1,
            observed_utc_unix_nanos: verification_frozen_utc_unix_nanos.checked_add(1)?,
            observed_monotonic_nanos: 1,
            directory_flush_supported: true,
            sync_policy_sha256: host_verification_registration
                .record()
                .sync_policy_sha256
                .clone(),
            sync_inventory_complete: true,
            roots_outside_sync_roots: true,
            backup_policy_sha256: host_verification_registration
                .record()
                .backup_policy_sha256
                .clone(),
            backup_inventory_complete: true,
            roots_excluded_from_owned_backup_sets: true,
            indexing_disabled: true,
            acl_policy_sha256: host_verification_registration
                .record()
                .acl_policy_sha256
                .clone(),
            acl_inheritance_protected: true,
            acl_required_access_verified: true,
            acl_least_privilege_verified: true,
            acl_authorized_readers_verified: true,
            unexpected_read_principal_count: 0,
            unexpected_write_principal_count: 0,
            clock_monitor_policy_sha256: host_verification_registration
                .record()
                .clock_monitor_policy_sha256
                .clone(),
            clock_monitor_backend_id: host_verification_registration
                .record()
                .clock_monitor_backend_id
                .clone(),
            clock: Rt0ReferenceClockObservation {
                status: Rt0ClockMonitorStatus::Synchronized,
                utc_source: host_verification_registration.record().utc_source.clone(),
                monotonic_source: host_verification_registration
                    .record()
                    .monotonic_source
                    .clone(),
                offset_micros: Some(1),
                uncertainty_micros: Some(1),
                last_success_age_millis: Some(1),
                sleep_resume_generation: 0,
                sleep_resume_observed: false,
            },
            probe_failure: None,
            verifier_mutation_performed: false,
            network_contacted: false,
            provider_contacted: false,
            claims: Rt0ClaimLimits::conservative(),
        },
        &host_verification_registration,
    )
    .ok()?;
    let mut second_host_verification_record = host_verification_observation.record().clone();
    second_host_verification_record.observation_id =
        "rt0-windows-host-verification-fuzz-observation-2".to_owned();
    second_host_verification_record.protected_observation_sha256 = repeated_hash('f');
    second_host_verification_record.sequence = 2;
    second_host_verification_record.observed_utc_unix_nanos = second_host_verification_record
        .observed_utc_unix_nanos
        .checked_add(1)?;
    second_host_verification_record.observed_monotonic_nanos = second_host_verification_record
        .observed_monotonic_nanos
        .checked_add(1)?;
    let second_host_verification_observation = prepare_rt0_windows_host_verification_observation(
        second_host_verification_record,
        &host_verification_registration,
    )
    .ok()?;
    let host_verification_assessment = assess_rt0_windows_host_verification(
        &host_verification_registration,
        &[
            host_verification_observation.clone(),
            second_host_verification_observation.clone(),
        ],
    )
    .ok()?;
    if host_verification_assessment.verdict != Rt0WindowsHostVerificationVerdict::ReadyForReprobe {
        return None;
    }
    let host_verification_result = prepare_rt0_windows_host_verification_result(
        Rt0WindowsHostVerificationResult {
            schema_version: RT0_WINDOWS_HOST_VERIFICATION_RESULT_SCHEMA.to_owned(),
            verification_id: "rt0-windows-host-verification-fuzz-result-0001".to_owned(),
            registration_sha256: host_verification_registration.canonical_sha256().to_hex(),
            source_commit: host_verification_registration
                .record()
                .target_source_commit
                .clone(),
            source_tree: host_verification_registration
                .record()
                .target_source_tree
                .clone(),
            verifier_implementation_sha256: host_verification_registration
                .record()
                .verifier_implementation_sha256
                .clone(),
            started_utc_unix_nanos: verification_frozen_utc_unix_nanos,
            ended_utc_unix_nanos: second_host_verification_observation
                .record()
                .observed_utc_unix_nanos
                .checked_add(1)?,
            private_evidence_sha256: repeated_hash('a'),
            private_evidence_bytes: 1,
            private_evidence_retained_outside_repository: true,
            change_record_sha256: repeated_hash('3'),
            observation_sha256: vec![
                host_verification_observation.canonical_sha256().to_hex(),
                second_host_verification_observation
                    .canonical_sha256()
                    .to_hex(),
            ],
            observations: vec![
                host_verification_observation.record().clone(),
                second_host_verification_observation.record().clone(),
            ],
            assessment: host_verification_assessment,
            disposition: Rt0WindowsHostVerificationDisposition::CompleteReadyForReprobe,
            immutable_no_go_baseline_retained: true,
            ready_for_reprobe: true,
            reference_host_boundary_prepared: false,
            verifier_mutation_performed: false,
            network_contacted: false,
            provider_contacted: false,
            actual_reference_host_qualified: false,
            claims: Rt0ClaimLimits::conservative(),
        },
        &host_verification_registration,
    )
    .ok()?;
    let ordinary_log_context = prepare_rt0_ordinary_log_context(&activation, &control, 1).ok()?;
    let ordinary_log_registration = prepare_rt0_ordinary_log_sink_registration(
        &ordinary_log_context,
        ordinary_log_context.maximum_local_retention_seconds(),
    )
    .ok()?;
    let mut ordinary_log_emitter = Rt0OrdinaryLogEmitter::new(
        ordinary_log_context.clone(),
        NullOrdinaryLogSink {
            registration: ordinary_log_registration,
        },
    )
    .ok()?;
    let ordinary_log_event = ordinary_log_emitter
        .emit(Rt0OrdinaryLogObservation::RunStarted)
        .ok()?;
    Some(FuzzContext {
        activation,
        control,
        result,
        revocation,
        deletion,
        intent,
        tombstone,
        successor,
        host_profile,
        clock_profile,
        host_observation,
        host_probe_result,
        host_verification_registration,
        host_verification_observation,
        host_verification_result,
        ordinary_log_context,
        ordinary_log_event,
    })
}

fn raw_objects() -> Vec<Rt0RawObjectReference> {
    vec![
        Rt0RawObjectReference {
            kind: Rt0RawObjectKind::Chunk,
            file_name: format!("{}.eewc", repeated_hash('a')),
            sha256: repeated_hash('a'),
            bytes: 128,
        },
        Rt0RawObjectReference {
            kind: Rt0RawObjectKind::Manifest,
            file_name: format!("{}.manifest.json", repeated_hash('b')),
            sha256: repeated_hash('b'),
            bytes: 256,
        },
    ]
}

fn repeated_hash(byte: char) -> String {
    std::iter::repeat_n(byte, 64).collect()
}

fn trim_one_line_ending(mut data: &[u8]) -> &[u8] {
    if let Some(stripped) = data.strip_suffix(b"\n") {
        data = stripped;
    }
    if let Some(stripped) = data.strip_suffix(b"\r") {
        data = stripped;
    }
    data
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reviewed_reference_host_seeds_reach_all_four_reader_success_paths()
    -> Result<(), Box<dyn std::error::Error>> {
        let context = fuzz_context().ok_or("RT0 fuzz context is unavailable")?;
        let host = decode_compact_seed(b"valid-reference-host-profile")
            .ok_or("host-profile seed did not decode")?;
        let clock = decode_compact_seed(b"valid-reference-clock-profile")
            .ok_or("clock-profile seed did not decode")?;
        let observation = decode_compact_seed(b"valid-reference-host-observation")
            .ok_or("host-observation seed did not decode")?;
        let probe_result = decode_compact_seed(b"valid-reference-host-probe-result")
            .ok_or("host-probe-result seed did not decode")?;
        assert_eq!(host.first(), Some(&7));
        assert_eq!(clock.first(), Some(&8));
        assert_eq!(observation.first(), Some(&9));
        assert_eq!(probe_result.first(), Some(&10));
        verify_rt0_reference_host_profile_bytes(&host[1..])?;
        verify_rt0_reference_clock_profile_bytes(&clock[1..])?;
        verify_rt0_reference_host_observation_bytes(
            &observation[1..],
            &context.host_profile,
            &context.clock_profile,
        )?;
        verify_rt0_reference_host_probe_result_bytes(&probe_result[1..])?;
        Ok(())
    }

    #[test]
    fn reviewed_windows_verification_seeds_reach_all_three_reader_success_paths()
    -> Result<(), Box<dyn std::error::Error>> {
        let context = fuzz_context().ok_or("RT0 fuzz context is unavailable")?;
        let registration = decode_compact_seed(b"valid-windows-host-verification-registration")
            .ok_or("verification-registration seed did not decode")?;
        let observation = decode_compact_seed(b"valid-windows-host-verification-observation")
            .ok_or("verification-observation seed did not decode")?;
        let result = decode_compact_seed(b"valid-windows-host-verification-result")
            .ok_or("verification-result seed did not decode")?;
        assert_eq!(registration.first(), Some(&11));
        assert_eq!(observation.first(), Some(&12));
        assert_eq!(result.first(), Some(&13));
        verify_rt0_windows_host_verification_registration_bytes(
            &registration[1..],
            &context.host_probe_result,
        )?;
        verify_rt0_windows_host_verification_observation_bytes(
            &observation[1..],
            &context.host_verification_registration,
        )?;
        verify_rt0_windows_host_verification_result_bytes(
            &result[1..],
            &context.host_verification_registration,
        )?;
        Ok(())
    }

    #[test]
    fn reviewed_ordinary_log_seed_reaches_reader_success_path()
    -> Result<(), Box<dyn std::error::Error>> {
        let context = fuzz_context().ok_or("RT0 fuzz context is unavailable")?;
        let event =
            decode_compact_seed(b"valid-ordinary-log").ok_or("ordinary-log seed did not decode")?;
        assert_eq!(event.first(), Some(&14));
        verify_rt0_ordinary_log_event_bytes(&event[1..], &context.ordinary_log_context)?;
        Ok(())
    }
}
