use std::sync::Arc;

use eew_capture::{
    CAPTURE_COMPRESSION_PROFILE_V2, CaptureStorage, CaptureStorageIdentity,
    FilesystemCaptureStorage,
};
use tempfile::TempDir;

use super::*;
use crate::{RawCaptureActivation, verify_raw_capture_activation_bytes};

fn hash(byte: char) -> String {
    std::iter::repeat_n(byte, 64).collect()
}

fn test_storage_identity(stable_identifier: &[u8]) -> (CaptureStorageIdentity, String) {
    const NAMESPACE: &str = "test";
    let identity = CaptureStorageIdentity::from_stable_bytes(NAMESPACE, stable_identifier);
    (identity, identity.registration_sha256().to_hex())
}

fn activation_record() -> Result<RawCaptureActivation, Box<dyn std::error::Error>> {
    let bytes = include_bytes!("../../../fuzz/corpus/raw_capture_activation/valid-activation");
    let mut value: RawCaptureActivation = serde_json::from_slice(bytes)?;
    value.rights.attribution_text = EXPECTED_ATTRIBUTION.to_owned();
    value.formats.compression = CAPTURE_COMPRESSION_PROFILE_V2.to_owned();
    value.limits.maximum_file_count = POLICY_FILE_COUNT;
    value.limits.available_bytes = POLICY_REQUIRED_AVAILABLE_BYTES;
    value.host.available_bytes = POLICY_REQUIRED_AVAILABLE_BYTES;
    value.host.capture_root_identity_sha256 = test_storage_identity(b"raw").1;
    value.host.ledger_root_identity_sha256 = test_storage_identity(b"ledger").1;
    value.operations.output_root_identity_sha256 = test_storage_identity(b"output").1;
    value
        .gate_decisions
        .iter_mut()
        .find(|decision| decision.gate == ActivationGate::G01)
        .ok_or("missing G01")?
        .evidence
        .insert(
            0,
            ActivationEvidenceReference {
                id: "adr0065-rights-retention-policy".to_owned(),
                sha256: hash('9'),
            },
        );
    Ok(value)
}

fn activation() -> Result<ValidatedRawCaptureActivation, Box<dyn std::error::Error>> {
    let record = activation_record()?;
    Ok(verify_raw_capture_activation_bytes(&serde_json::to_vec(
        &record,
    )?)?)
}

fn control_record(activation: &ValidatedRawCaptureActivation) -> Rt0ControlRegistration {
    let record = activation.record();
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
        retention_root_identity_sha256: test_storage_identity(b"retention").1,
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
        maximum_artifact_bytes: MAX_RT0_CONTROL_ARTIFACT_BYTES as u64,
        manual_deletion_required: true,
        automatic_retry_permitted: false,
        same_activation_reuse_permitted: false,
        in_place_scope_change_permitted: false,
        provider_construction_enabled: false,
        claims: Rt0ClaimLimits::conservative(),
    }
}

fn control(
    activation: &ValidatedRawCaptureActivation,
) -> Result<ValidatedRt0ControlRegistration, Rt0ControlError> {
    prepare_rt0_control_registration(control_record(activation), activation)
}

fn runtime_binding(
    activation: &ValidatedRawCaptureActivation,
    control: &ValidatedRt0ControlRegistration,
) -> Rt0RuntimeBinding {
    let record = activation.record();
    Rt0RuntimeBinding {
        source_commit: record.software.source_commit.clone(),
        source_tree: record.software.source_tree.clone(),
        cargo_lock_sha256: record.software.cargo_lock_sha256.clone(),
        fuzz_cargo_lock_sha256: record.software.fuzz_cargo_lock_sha256.clone(),
        executable_name: record.software.executable_name.clone(),
        executable_sha256: record.software.executable_sha256.clone(),
        configuration_sha256: record.software.configuration_sha256.clone(),
        rust_toolchain: record.software.rust_toolchain.clone(),
        command_argv: record.software.command_argv.clone(),
        host_profile_sha256: record.host.profile.sha256.clone(),
        clock_profile_sha256: record.clock.profile.sha256.clone(),
        capture_root_identity_sha256: record.host.capture_root_identity_sha256.clone(),
        ledger_root_identity_sha256: record.host.ledger_root_identity_sha256.clone(),
        output_root_identity_sha256: record.operations.output_root_identity_sha256.clone(),
        retention_root_identity_sha256: control.record.retention_root_identity_sha256.clone(),
    }
}

fn roots() -> Result<Rt0StorageRootIdentities, Rt0ControlError> {
    Rt0StorageRootIdentities::new(
        test_storage_identity(b"raw").0,
        test_storage_identity(b"ledger").0,
        test_storage_identity(b"output").0,
        test_storage_identity(b"retention").0,
    )
}

fn raw_objects() -> Vec<Rt0RawObjectReference> {
    vec![
        Rt0RawObjectReference {
            kind: Rt0RawObjectKind::Chunk,
            file_name: format!("{}.eewc", hash('a')),
            sha256: hash('a'),
            bytes: 128,
        },
        Rt0RawObjectReference {
            kind: Rt0RawObjectKind::Manifest,
            file_name: format!("{}.manifest.json", hash('b')),
            sha256: hash('b'),
            bytes: 256,
        },
    ]
}

fn metrics(raw_remaining: u64) -> Rt0Metrics {
    let counters = RT0_COUNTER_IDS
        .iter()
        .map(|id| Rt0CounterMetric {
            id: (*id).to_owned(),
            value: match *id {
                "accepted_records" | "complete_frames" | "forwarded_records"
                | "persisted_records" | "sessions" | "verified_records" => 1,
                "connection_attempts" => 1,
                "finalized_files" => 2,
                "original_payload_bytes" => 10,
                "requested_streams" => 3,
                _ => 0,
            },
        })
        .collect();
    let start = 1_800_000_000_000_000_100_u64;
    let scalars = RT0_SCALAR_IDS
        .iter()
        .map(|(id, unit)| Rt0ScalarMetric {
            id: (*id).to_owned(),
            unit: *unit,
            value: match *id {
                "actual_start_utc_unix_nanos" => Some(start),
                "actual_stop_utc_unix_nanos" => Some(start + 1_000),
                "maximum_observed_queue_depth" => Some(1),
                "minimum_observed_free_bytes" => Some(POLICY_REQUIRED_AVAILABLE_BYTES),
                "monotonic_run_duration_nanos" => Some(1_000),
                "raw_objects_remaining_at_report" => Some(raw_remaining),
                _ => None,
            },
        })
        .collect();
    let mut histograms = Vec::new();
    for id in RT0_DURATION_HISTOGRAM_IDS {
        histograms.push(Rt0HistogramMetric {
            id: id.to_owned(),
            unit: Rt0MetricUnit::Microseconds,
            upper_bounds_inclusive: RT0_DURATION_HISTOGRAM_BOUNDS.to_vec(),
            bucket_counts_with_overflow: vec![0; RT0_DURATION_HISTOGRAM_BOUNDS.len() + 1],
            sample_count: 0,
            missing_samples: 0,
        });
    }
    for id in RT0_BYTE_HISTOGRAM_IDS {
        histograms.push(Rt0HistogramMetric {
            id: id.to_owned(),
            unit: Rt0MetricUnit::Bytes,
            upper_bounds_inclusive: RT0_BYTE_HISTOGRAM_BOUNDS.to_vec(),
            bucket_counts_with_overflow: vec![0; RT0_BYTE_HISTOGRAM_BOUNDS.len() + 1],
            sample_count: 0,
            missing_samples: 0,
        });
    }
    Rt0Metrics {
        schema_version: RT0_METRICS_SCHEMA.to_owned(),
        counters,
        scalars,
        histograms,
        clock_states: RT0_CLOCK_STATE_IDS
            .iter()
            .map(|state| Rt0ClockStateMetric {
                state: (*state).to_owned(),
                count: 0,
            })
            .collect(),
        clock_observation: Rt0ClockObservationMetric {
            unit: Rt0MetricUnit::Microseconds,
            observed_samples: 0,
            missing_samples: 0,
            maximum_absolute_offset_micros: None,
            maximum_uncertainty_micros: None,
        },
        data_age: Rt0ConditionalDataAgeMetric {
            id: "provider_record_end_to_local_receipt_age_micros".to_owned(),
            unit: Rt0MetricUnit::Microseconds,
            upper_bounds_inclusive: RT0_DURATION_HISTOGRAM_BOUNDS.to_vec(),
            bucket_counts_with_overflow: vec![0; RT0_DURATION_HISTOGRAM_BOUNDS.len() + 1],
            sample_count: 0,
            missing_samples: 0,
            suppressed_negative_or_uncertain_samples: 0,
            called_network_latency: false,
        },
        percentiles_reported: false,
        floating_point_means_reported: false,
    }
}

fn result_record(
    activation: &ValidatedRawCaptureActivation,
    control: &ValidatedRt0ControlRegistration,
) -> Rt0Result {
    Rt0Result {
        schema_version: RT0_RESULT_SCHEMA.to_owned(),
        revision: 1,
        previous_result_sha256: None,
        activation_registration_id: activation.registration_id().to_owned(),
        activation_sha256: activation.canonical_sha256().to_hex(),
        control_registration_id: control.record.control_registration_id.clone(),
        control_registration_sha256: control.canonical_sha256().to_hex(),
        run_id: "rt0-fr-run-0001".to_owned(),
        status: Rt0ResultStatus::CompletedBounded,
        stop_reason: Rt0StopReason::CompletedSingleRun,
        metrics: metrics(2),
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
            sha256: hash('c'),
        }],
        raw_objects: raw_objects(),
        revocation_sha256: None,
        retention_tombstone_sha256: None,
        attribution_text: EXPECTED_ATTRIBUTION.to_owned(),
        claims: Rt0ClaimLimits::conservative(),
    }
}

fn revocation_record(
    activation: &ValidatedRawCaptureActivation,
    control: &ValidatedRt0ControlRegistration,
    result: &ValidatedRt0Result,
) -> Rt0Revocation {
    Rt0Revocation {
        schema_version: RT0_REVOCATION_SCHEMA.to_owned(),
        activation_registration_id: activation.registration_id().to_owned(),
        activation_sha256: activation.canonical_sha256().to_hex(),
        control_registration_id: control.record.control_registration_id.clone(),
        control_registration_sha256: control.canonical_sha256().to_hex(),
        result_sha256: result.canonical_sha256().to_hex(),
        actor_role: Rt0RevocationActorRole::OperationsOwner,
        actor_named_identity: activation.record().operations.stop_owner.clone(),
        effective_utc_unix_nanos: 1_800_000_000_000_001_101,
        reason: Rt0StopReason::CompletedSingleRun,
        last_durable_event_sha256: Some(hash('d')),
        last_durable_record_sha256: Some(hash('e')),
        automatic_retry_permitted: false,
        same_activation_reuse_permitted: false,
        new_contact_requires_new_activation_and_all_approvals: true,
        claims: Rt0ClaimLimits::conservative(),
    }
}

fn deletion_record(
    activation: &ValidatedRawCaptureActivation,
    control: &ValidatedRt0ControlRegistration,
    result: &ValidatedRt0Result,
    revocation: &ValidatedRt0Revocation,
) -> Result<Rt0DeletionRegistration, Rt0ControlError> {
    let inventory = result.record.raw_objects.clone();
    Ok(Rt0DeletionRegistration {
        schema_version: RT0_DELETION_REGISTRATION_SCHEMA.to_owned(),
        deletion_registration_id: "rt0-fr-delete-0001".to_owned(),
        attempt_ordinal: 1,
        previous_tombstone_sha256: None,
        activation_registration_id: activation.registration_id().to_owned(),
        activation_sha256: activation.canonical_sha256().to_hex(),
        control_registration_id: control.record.control_registration_id.clone(),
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
        ledger_root_identity_sha256: activation.record().host.ledger_root_identity_sha256.clone(),
        output_root_identity_sha256: activation
            .record()
            .operations
            .output_root_identity_sha256
            .clone(),
        retention_root_identity_sha256: control.record.retention_root_identity_sha256.clone(),
        raw_inventory_sha256: rt0_raw_inventory_sha256(&inventory)?,
        raw_inventory: inventory,
        automatic_deletion: false,
        secure_erasure_claimed: false,
        claims: Rt0ClaimLimits::conservative(),
    })
}

fn intent_record(
    activation: &ValidatedRawCaptureActivation,
    control: &ValidatedRt0ControlRegistration,
    deletion: &ValidatedRt0DeletionRegistration,
) -> Rt0DeletionIntent {
    Rt0DeletionIntent {
        schema_version: RT0_DELETION_INTENT_SCHEMA.to_owned(),
        deletion_registration_id: deletion.record.deletion_registration_id.clone(),
        deletion_attempt_ordinal: deletion.record.attempt_ordinal,
        deletion_registration_sha256: deletion.canonical_sha256().to_hex(),
        activation_registration_id: activation.registration_id().to_owned(),
        activation_sha256: activation.canonical_sha256().to_hex(),
        control_registration_id: control.record.control_registration_id.clone(),
        control_registration_sha256: control.canonical_sha256().to_hex(),
        created_utc_unix_nanos: deletion.record.registered_utc_unix_nanos + 1,
        operations_actor_named_identity: deletion.record.operations_actor_named_identity.clone(),
        data_provenance_actor_named_identity: deletion
            .record
            .data_provenance_actor_named_identity
            .clone(),
        raw_inventory: deletion.record.raw_inventory.clone(),
        raw_inventory_sha256: deletion.record.raw_inventory_sha256.clone(),
        destructive_operation_started: false,
        claims: Rt0ClaimLimits::conservative(),
    }
}

fn tombstone_record(
    activation: &ValidatedRawCaptureActivation,
    control: &ValidatedRt0ControlRegistration,
    deletion: &ValidatedRt0DeletionRegistration,
    intent: &ValidatedRt0DeletionIntent,
    result: &ValidatedRt0Result,
) -> Rt0RetentionTombstone {
    Rt0RetentionTombstone {
        schema_version: RT0_RETENTION_TOMBSTONE_SCHEMA.to_owned(),
        deletion_registration_id: deletion.record.deletion_registration_id.clone(),
        deletion_attempt_ordinal: deletion.record.attempt_ordinal,
        deletion_registration_sha256: deletion.canonical_sha256().to_hex(),
        deletion_intent_sha256: intent.canonical_sha256().to_hex(),
        activation_registration_id: activation.registration_id().to_owned(),
        activation_sha256: activation.canonical_sha256().to_hex(),
        control_registration_id: control.record.control_registration_id.clone(),
        control_registration_sha256: control.canonical_sha256().to_hex(),
        finalized_utc_unix_nanos: intent.record.created_utc_unix_nanos + 1,
        operations_actor_named_identity: deletion.record.operations_actor_named_identity.clone(),
        data_provenance_actor_named_identity: deletion
            .record
            .data_provenance_actor_named_identity
            .clone(),
        reason: deletion.record.reason,
        outcomes: intent
            .record
            .raw_inventory
            .iter()
            .cloned()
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
    }
}

#[test]
fn complete_control_chain_round_trips_without_contact_or_mutation()
-> Result<(), Box<dyn std::error::Error>> {
    let activation = activation()?;
    let control = control(&activation)?;
    let read_control =
        verify_rt0_control_registration_bytes(control.canonical_bytes(), &activation)?;
    assert_eq!(read_control, control);
    let mismatched_roots = Rt0StorageRootIdentities::new(
        test_storage_identity(b"raw").0,
        test_storage_identity(b"ledger").0,
        test_storage_identity(b"output").0,
        test_storage_identity(b"different-retention").0,
    )?;
    assert!(
        prepare_rt0_precontact_authority(
            activation.clone(),
            control.clone(),
            runtime_binding(&activation, &control),
            mismatched_roots,
        )
        .is_err()
    );
    let authority = prepare_rt0_precontact_authority(
        activation.clone(),
        control.clone(),
        runtime_binding(&activation, &control),
        roots()?,
    )?;
    assert!(!authority.provider_contacted());

    let result = prepare_rt0_result(
        result_record(&activation, &control),
        &activation,
        &control,
        None,
        None,
        None,
    )?;
    assert_eq!(
        verify_rt0_result_bytes(
            result.canonical_bytes(),
            &activation,
            &control,
            None,
            None,
            None,
        )?,
        result
    );
    let revocation = prepare_rt0_revocation(
        revocation_record(&activation, &control, &result),
        &activation,
        &control,
        &result,
    )?;
    assert_eq!(
        verify_rt0_revocation_bytes(revocation.canonical_bytes(), &activation, &control, &result,)?,
        revocation
    );
    let deletion = prepare_rt0_deletion_registration(
        deletion_record(&activation, &control, &result, &revocation)?,
        &activation,
        &control,
        &result,
        &revocation,
        None,
    )?;
    assert_eq!(
        verify_rt0_deletion_registration_bytes(
            deletion.canonical_bytes(),
            &activation,
            &control,
            &result,
            &revocation,
            None,
        )?,
        deletion
    );
    let intent = prepare_rt0_deletion_intent(
        intent_record(&activation, &control, &deletion),
        &activation,
        &control,
        &deletion,
    )?;
    assert_eq!(
        verify_rt0_deletion_intent_bytes(
            intent.canonical_bytes(),
            &activation,
            &control,
            &deletion,
        )?,
        intent
    );
    let tombstone = prepare_rt0_retention_tombstone(
        tombstone_record(&activation, &control, &deletion, &intent, &result),
        &activation,
        &control,
        &deletion,
        &intent,
        &result,
    )?;
    assert_eq!(
        verify_rt0_retention_tombstone_bytes(
            tombstone.canonical_bytes(),
            &activation,
            &control,
            &deletion,
            &intent,
            &result,
        )?,
        tombstone
    );

    let mut successor = result_record(&activation, &control);
    successor.revision = 2;
    successor.previous_result_sha256 = Some(result.canonical_sha256().to_hex());
    successor.revocation_sha256 = Some(revocation.canonical_sha256().to_hex());
    successor.retention_tombstone_sha256 = Some(tombstone.canonical_sha256().to_hex());
    successor.metrics = metrics(0);
    let successor = prepare_rt0_result(
        successor,
        &activation,
        &control,
        Some(&result),
        Some(&revocation),
        Some(&tombstone),
    )?;
    assert_eq!(
        control.canonical_sha256().to_hex(),
        "6e3a60e81c29b860fe027195ac6063d8965af1c12bccbbc4e1f51c0398258721"
    );
    assert_eq!(
        result.canonical_sha256().to_hex(),
        "ff2bf3fff50de3d73d3b0fdba9987eed6e1bc353d26d001491836ddd13b18f61"
    );
    assert_eq!(
        revocation.canonical_sha256().to_hex(),
        "ce9606bbcfec822cd416cc7b8c92862b22f3174ecd2d93e4517fb401f2252b1c"
    );
    assert_eq!(
        deletion.canonical_sha256().to_hex(),
        "795be45d25a8564445583fd4209e928501aa8d60e999687db7d8fb114ef7df72"
    );
    assert_eq!(
        intent.canonical_sha256().to_hex(),
        "88dd482a652dcf9ca7f37ee1fc6f543539f13d7d7be6b19d419b096676e5568e"
    );
    assert_eq!(
        tombstone.canonical_sha256().to_hex(),
        "70892acf30f741a2e1251c4656a9da08317e245a79e36a9ca1e575436b89c4d5"
    );
    assert_eq!(
        successor.canonical_sha256().to_hex(),
        "4f02ae631f4a3cb2aee1031ac2bab66e9569e41f1cc2465abb574be7dd7a461b"
    );
    Ok(())
}

#[test]
fn control_rejects_noncanonical_unknown_oversized_drift_and_aliases()
-> Result<(), Box<dyn std::error::Error>> {
    let activation = activation()?;
    let control = control(&activation)?;
    let mut spaced = control.canonical_bytes().to_vec();
    spaced.push(b'\n');
    assert!(matches!(
        verify_rt0_control_registration_bytes(&spaced, &activation),
        Err(Rt0ControlError::NonCanonical)
    ));
    let mut unknown: serde_json::Value = serde_json::from_slice(control.canonical_bytes())?;
    unknown
        .as_object_mut()
        .ok_or("control is not object")?
        .insert("unknown".to_owned(), serde_json::Value::Bool(true));
    assert!(
        verify_rt0_control_registration_bytes(&serde_json::to_vec(&unknown)?, &activation).is_err()
    );
    assert!(matches!(
        verify_rt0_control_registration_bytes(
            &vec![b' '; MAX_RT0_CONTROL_ARTIFACT_BYTES + 1],
            &activation,
        ),
        Err(Rt0ControlError::TooLarge { .. })
    ));
    let mut drift = control_record(&activation);
    drift.provider_construction_enabled = true;
    assert!(prepare_rt0_control_registration(drift, &activation).is_err());
    let mut namespace_collision = control_record(&activation);
    namespace_collision.revocation_file_name =
        format!("{}{}", hash('a'), RT0_RESULT_REVISION_FILE_SUFFIX);
    assert!(prepare_rt0_control_registration(namespace_collision, &activation).is_err());
    let mut case_alias = control_record(&activation);
    case_alias.revocation_file_name = case_alias.machine_result_file_name.to_ascii_uppercase();
    assert!(prepare_rt0_control_registration(case_alias, &activation).is_err());
    let identity = CaptureStorageIdentity::from_stable_bytes("test", b"same");
    assert!(Rt0StorageRootIdentities::new(identity, identity, identity, identity).is_err());
    Ok(())
}

#[test]
fn result_metrics_contact_claim_and_inventory_tamper_fail_closed()
-> Result<(), Box<dyn std::error::Error>> {
    let activation = activation()?;
    let control = control(&activation)?;
    let baseline = result_record(&activation, &control);

    let mut missing_counter = baseline.clone();
    missing_counter.metrics.counters.pop();
    assert!(prepare_rt0_result(missing_counter, &activation, &control, None, None, None).is_err());

    let mut bucket = baseline.clone();
    bucket.metrics.histograms[0].upper_bounds_inclusive[0] += 1;
    assert!(prepare_rt0_result(bucket, &activation, &control, None, None, None).is_err());

    let mut sample_count = baseline.clone();
    sample_count.metrics.histograms[0].sample_count = 1;
    assert!(prepare_rt0_result(sample_count, &activation, &control, None, None, None).is_err());

    let mut observed_clock = baseline.clone();
    observed_clock.metrics.clock_observation.observed_samples = 1;
    observed_clock
        .metrics
        .clock_observation
        .maximum_absolute_offset_micros = Some(100);
    observed_clock
        .metrics
        .clock_observation
        .maximum_uncertainty_micros = Some(50);
    observed_clock.metrics.clock_states[4].count = 1;
    assert!(
        prepare_rt0_result(
            observed_clock.clone(),
            &activation,
            &control,
            None,
            None,
            None,
        )
        .is_ok()
    );
    observed_clock
        .metrics
        .clock_observation
        .maximum_uncertainty_micros = None;
    assert!(prepare_rt0_result(observed_clock, &activation, &control, None, None, None,).is_err());

    let mut contact = baseline.clone();
    contact.contact.provider_contacted = false;
    assert!(prepare_rt0_result(contact, &activation, &control, None, None, None).is_err());

    let mut no_payload_request = baseline.clone();
    no_payload_request.contact.data_command_sent = false;
    no_payload_request.contact.waveform_payload_requested = false;
    no_payload_request.contact.waveform_payload_received = false;
    assert!(
        prepare_rt0_result(no_payload_request, &activation, &control, None, None, None,).is_err()
    );

    let mut claims = baseline.clone();
    claims.claims.warning_capability = true;
    assert!(prepare_rt0_result(claims, &activation, &control, None, None, None).is_err());

    let mut path = baseline;
    path.raw_objects[0].file_name = "../raw.eewc".to_owned();
    assert!(prepare_rt0_result(path, &activation, &control, None, None, None).is_err());
    Ok(())
}

#[test]
fn revocation_and_deletion_ordering_tamper_fail_closed() -> Result<(), Box<dyn std::error::Error>> {
    let activation = activation()?;
    let control = control(&activation)?;
    let result = prepare_rt0_result(
        result_record(&activation, &control),
        &activation,
        &control,
        None,
        None,
        None,
    )?;
    let mut bad_actor = revocation_record(&activation, &control, &result);
    bad_actor.actor_named_identity = "Different operator".to_owned();
    assert!(prepare_rt0_revocation(bad_actor, &activation, &control, &result).is_err());
    let revocation = prepare_rt0_revocation(
        revocation_record(&activation, &control, &result),
        &activation,
        &control,
        &result,
    )?;
    let deletion = prepare_rt0_deletion_registration(
        deletion_record(&activation, &control, &result, &revocation)?,
        &activation,
        &control,
        &result,
        &revocation,
        None,
    )?;
    let intent = prepare_rt0_deletion_intent(
        intent_record(&activation, &control, &deletion),
        &activation,
        &control,
        &deletion,
    )?;

    let mut already_missing = tombstone_record(&activation, &control, &deletion, &intent, &result);
    already_missing.outcomes[1].disposition = Rt0DeletionOutcomeDisposition::AlreadyMissing;
    already_missing.incident_required = true;
    already_missing.new_deletion_registration_required = false;
    prepare_rt0_retention_tombstone(
        already_missing.clone(),
        &activation,
        &control,
        &deletion,
        &intent,
        &result,
    )?;
    already_missing.new_deletion_registration_required = true;
    assert!(
        prepare_rt0_retention_tombstone(
            already_missing,
            &activation,
            &control,
            &deletion,
            &intent,
            &result,
        )
        .is_err()
    );

    let mut late = tombstone_record(&activation, &control, &deletion, &intent, &result);
    late.finalized_utc_unix_nanos = deletion.record.deletion_deadline_utc_unix_nanos + 1;
    assert!(
        prepare_rt0_retention_tombstone(
            late.clone(),
            &activation,
            &control,
            &deletion,
            &intent,
            &result,
        )
        .is_err()
    );
    late.incident_required = true;
    prepare_rt0_retention_tombstone(late, &activation, &control, &deletion, &intent, &result)?;

    let mut outcomes = tombstone_record(&activation, &control, &deletion, &intent, &result);
    outcomes.outcomes[0].disposition = Rt0DeletionOutcomeDisposition::Failed;
    outcomes.raw_objects_remaining = 2;
    outcomes.incident_required = true;
    outcomes.new_deletion_registration_required = true;
    assert!(
        prepare_rt0_retention_tombstone(
            outcomes.clone(),
            &activation,
            &control,
            &deletion,
            &intent,
            &result,
        )
        .is_err()
    );
    outcomes.outcomes[1].disposition = Rt0DeletionOutcomeDisposition::NotAttemptedAfterFailure;
    let failed_tombstone = prepare_rt0_retention_tombstone(
        outcomes,
        &activation,
        &control,
        &deletion,
        &intent,
        &result,
    )?;

    let mut successor_record = result_record(&activation, &control);
    successor_record.revision = 2;
    successor_record.previous_result_sha256 = Some(result.canonical_sha256().to_hex());
    successor_record.revocation_sha256 = Some(revocation.canonical_sha256().to_hex());
    successor_record.retention_tombstone_sha256 =
        Some(failed_tombstone.canonical_sha256().to_hex());
    let mut unrevoked_tombstone = successor_record.clone();
    unrevoked_tombstone.revocation_sha256 = None;
    assert!(
        prepare_rt0_result(
            unrevoked_tombstone,
            &activation,
            &control,
            Some(&result),
            None,
            Some(&failed_tombstone),
        )
        .is_err()
    );
    assert!(
        prepare_rt0_result(
            successor_record.clone(),
            &activation,
            &control,
            Some(&result),
            None,
            Some(&failed_tombstone),
        )
        .is_err()
    );
    assert!(
        prepare_rt0_result(
            successor_record.clone(),
            &activation,
            &control,
            Some(&result),
            Some(&revocation),
            None,
        )
        .is_err()
    );
    let successor = prepare_rt0_result(
        successor_record,
        &activation,
        &control,
        Some(&result),
        Some(&revocation),
        Some(&failed_tombstone),
    )?;
    let mut unbound_reduction = successor.record().clone();
    unbound_reduction.revision = 3;
    unbound_reduction.previous_result_sha256 = Some(successor.canonical_sha256().to_hex());
    unbound_reduction.metrics = metrics(1);
    assert!(
        prepare_rt0_result(
            unbound_reduction,
            &activation,
            &control,
            Some(&successor),
            None,
            None,
        )
        .is_err()
    );
    assert!(
        prepare_rt0_retention_tombstone(
            tombstone_record(&activation, &control, &deletion, &intent, &successor,),
            &activation,
            &control,
            &deletion,
            &intent,
            &successor,
        )
        .is_err()
    );
    let mut second_record = deletion_record(&activation, &control, &successor, &revocation)?;
    second_record.deletion_registration_id = "rt0-fr-delete-0002".to_owned();
    second_record.attempt_ordinal = 2;
    second_record.previous_tombstone_sha256 = Some(failed_tombstone.canonical_sha256().to_hex());
    second_record.registered_utc_unix_nanos = failed_tombstone.record.finalized_utc_unix_nanos + 1;
    second_record.result_sha256 = successor.canonical_sha256().to_hex();
    let second_deletion = prepare_rt0_deletion_registration(
        second_record,
        &activation,
        &control,
        &successor,
        &revocation,
        Some(&failed_tombstone),
    )?;
    let second_intent = prepare_rt0_deletion_intent(
        intent_record(&activation, &control, &second_deletion),
        &activation,
        &control,
        &second_deletion,
    )?;
    let second_tombstone = prepare_rt0_retention_tombstone(
        tombstone_record(
            &activation,
            &control,
            &second_deletion,
            &second_intent,
            &successor,
        ),
        &activation,
        &control,
        &second_deletion,
        &second_intent,
        &successor,
    )?;
    let mut final_record = successor.record().clone();
    final_record.revision = 3;
    final_record.previous_result_sha256 = Some(successor.canonical_sha256().to_hex());
    final_record.retention_tombstone_sha256 = Some(second_tombstone.canonical_sha256().to_hex());
    final_record.metrics = metrics(0);
    assert!(
        prepare_rt0_result(
            final_record.clone(),
            &activation,
            &control,
            Some(&successor),
            None,
            Some(&failed_tombstone),
        )
        .is_err()
    );
    prepare_rt0_result(
        final_record,
        &activation,
        &control,
        Some(&successor),
        None,
        Some(&second_tombstone),
    )?;
    Ok(())
}

#[test]
fn control_and_results_are_deterministic() -> Result<(), Box<dyn std::error::Error>> {
    let activation = activation()?;
    let left_control = control(&activation)?;
    let right_control = control(&activation)?;
    assert_eq!(
        left_control.canonical_bytes(),
        right_control.canonical_bytes()
    );
    assert_eq!(
        left_control.canonical_sha256(),
        right_control.canonical_sha256()
    );
    let left = prepare_rt0_result(
        result_record(&activation, &left_control),
        &activation,
        &left_control,
        None,
        None,
        None,
    )?;
    let right = prepare_rt0_result(
        result_record(&activation, &right_control),
        &activation,
        &right_control,
        None,
        None,
        None,
    )?;
    assert_eq!(left.canonical_bytes(), right.canonical_bytes());
    assert_eq!(left.canonical_sha256(), right.canonical_sha256());
    Ok(())
}

#[test]
fn immutable_writer_uses_registered_roots_no_clobber_and_readback()
-> Result<(), Box<dyn std::error::Error>> {
    let raw_dir = TempDir::new()?;
    let ledger_dir = TempDir::new()?;
    let output_dir = TempDir::new()?;
    let retention_dir = TempDir::new()?;
    let raw = Arc::new(FilesystemCaptureStorage::new(raw_dir.path())?);
    let ledger = Arc::new(FilesystemCaptureStorage::new(ledger_dir.path())?);
    let output = Arc::new(FilesystemCaptureStorage::new(output_dir.path())?);
    let retention = Arc::new(FilesystemCaptureStorage::new(retention_dir.path())?);
    let mut activation_record = activation_record()?;
    activation_record.host.capture_root_identity_sha256 = raw
        .storage_identity()
        .ok_or("raw identity absent")?
        .registration_sha256()
        .to_hex();
    activation_record.host.ledger_root_identity_sha256 = ledger
        .storage_identity()
        .ok_or("ledger identity absent")?
        .registration_sha256()
        .to_hex();
    activation_record.operations.output_root_identity_sha256 = output
        .storage_identity()
        .ok_or("output identity absent")?
        .registration_sha256()
        .to_hex();
    let activation = verify_raw_capture_activation_bytes(&serde_json::to_vec(&activation_record)?)?;
    let mut control_record = control_record(&activation);
    control_record.retention_root_identity_sha256 = retention
        .storage_identity()
        .ok_or("retention identity absent")?
        .registration_sha256()
        .to_hex();
    let control = prepare_rt0_control_registration(control_record, &activation)?;
    let storage_roots = Rt0StorageRootIdentities::new(
        raw.storage_identity().ok_or("raw identity absent")?,
        ledger.storage_identity().ok_or("ledger identity absent")?,
        output.storage_identity().ok_or("output identity absent")?,
        retention
            .storage_identity()
            .ok_or("retention identity absent")?,
    )?;
    let authority = prepare_rt0_precontact_authority(
        activation.clone(),
        control.clone(),
        runtime_binding(&activation, &control),
        storage_roots,
    )?;
    assert!(
        Rt0ControlArtifactWriter::new(authority.clone(), retention.clone(), output.clone(),)
            .is_err()
    );
    let writer = Rt0ControlArtifactWriter::new(authority, output.clone(), retention.clone())?;

    let result = prepare_rt0_result(
        result_record(&activation, &control),
        &activation,
        &control,
        None,
        None,
        None,
    )?;
    let result_receipt = writer.write_result(&result, None, None, None)?;
    assert_eq!(result_receipt.schema_version, RT0_CONTROL_RECEIPT_SCHEMA);
    assert_eq!(result_receipt.kind, Rt0ControlArtifactKind::Result);
    assert_eq!(
        output.read(&control.record.machine_result_file_name)?,
        result.canonical_bytes()
    );
    assert!(writer.write_result(&result, None, None, None).is_err());

    let revocation = prepare_rt0_revocation(
        revocation_record(&activation, &control, &result),
        &activation,
        &control,
        &result,
    )?;
    writer.write_revocation(&revocation, &result)?;
    let deletion = prepare_rt0_deletion_registration(
        deletion_record(&activation, &control, &result, &revocation)?,
        &activation,
        &control,
        &result,
        &revocation,
        None,
    )?;
    writer.write_deletion_registration(&deletion, &result, &revocation, None)?;
    let intent = prepare_rt0_deletion_intent(
        intent_record(&activation, &control, &deletion),
        &activation,
        &control,
        &deletion,
    )?;
    writer.write_deletion_intent(&intent, &deletion)?;
    let tombstone = prepare_rt0_retention_tombstone(
        tombstone_record(&activation, &control, &deletion, &intent, &result),
        &activation,
        &control,
        &deletion,
        &intent,
        &result,
    )?;
    writer.write_retention_tombstone(&tombstone, &deletion, &intent, &result)?;
    let mut successor_record = result_record(&activation, &control);
    successor_record.revision = 2;
    successor_record.previous_result_sha256 = Some(result.canonical_sha256().to_hex());
    successor_record.revocation_sha256 = Some(revocation.canonical_sha256().to_hex());
    successor_record.retention_tombstone_sha256 = Some(tombstone.canonical_sha256().to_hex());
    successor_record.metrics = metrics(0);
    let successor = prepare_rt0_result(
        successor_record,
        &activation,
        &control,
        Some(&result),
        Some(&revocation),
        Some(&tombstone),
    )?;
    let successor_receipt = writer.write_result(
        &successor,
        Some(&result),
        Some(&revocation),
        Some(&tombstone),
    )?;
    assert_eq!(
        successor_receipt.file_name,
        format!(
            "{}{}",
            successor.canonical_sha256().to_hex(),
            RT0_RESULT_REVISION_FILE_SUFFIX
        )
    );
    assert_eq!(output.list_file_names()?.len(), 3);
    assert_eq!(retention.list_file_names()?.len(), 3);
    assert!(raw.list_file_names()?.is_empty());
    assert!(ledger.list_file_names()?.is_empty());
    Ok(())
}
