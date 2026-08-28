use std::sync::OnceLock;

use eew_capture::CAPTURE_COMPRESSION_PROFILE_V2;
use eew_core::{
    ActivationEvidenceReference, ActivationGate, RT0_CONTROL_READER_SCHEMA,
    RT0_CONTROL_REGISTRATION_SCHEMA, RT0_DELETION_INTENT_FILE_SUFFIX, RT0_DELETION_INTENT_SCHEMA,
    RT0_DELETION_REGISTRATION_FILE_SUFFIX, RT0_DELETION_REGISTRATION_SCHEMA, RT0_METRICS_SCHEMA,
    RT0_RESULT_REVISION_FILE_SUFFIX, RT0_RESULT_SCHEMA, RT0_RETENTION_TOMBSTONE_FILE_SUFFIX,
    RT0_RETENTION_TOMBSTONE_SCHEMA, RT0_REVOCATION_SCHEMA, RawCaptureActivation, Rt0ClaimLimits,
    Rt0ContactAccounting, Rt0ControlRegistration, Rt0DeletionDeadlineState, Rt0DeletionIntent,
    Rt0DeletionOutcome, Rt0DeletionOutcomeDisposition, Rt0DeletionReason, Rt0DeletionRegistration,
    Rt0RawObjectKind, Rt0RawObjectReference, Rt0Result, Rt0ResultStatus, Rt0RetentionTombstone,
    Rt0Revocation, Rt0RevocationActorRole, Rt0StopReason, ValidatedRawCaptureActivation,
    ValidatedRt0ControlRegistration, ValidatedRt0DeletionIntent, ValidatedRt0DeletionRegistration,
    ValidatedRt0Result, ValidatedRt0RetentionTombstone, ValidatedRt0Revocation,
    prepare_rt0_control_registration, prepare_rt0_deletion_intent,
    prepare_rt0_deletion_registration, prepare_rt0_result, prepare_rt0_retention_tombstone,
    prepare_rt0_revocation, rt0_raw_inventory_sha256, verify_raw_capture_activation_bytes,
    verify_rt0_control_registration_bytes, verify_rt0_deletion_intent_bytes,
    verify_rt0_deletion_registration_bytes, verify_rt0_result_bytes,
    verify_rt0_retention_tombstone_bytes, verify_rt0_revocation_bytes,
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
    match mode % 7 {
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
        _ => {
            let _result = verify_rt0_result_bytes(
                bytes,
                &context.activation,
                &context.control,
                Some(&context.result),
                Some(&context.revocation),
                Some(&context.tombstone),
            );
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
    Some(FuzzContext {
        activation,
        control,
        result,
        revocation,
        deletion,
        intent,
        tombstone,
        successor,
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
