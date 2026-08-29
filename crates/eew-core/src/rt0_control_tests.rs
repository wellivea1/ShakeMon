use std::{fs, sync::Arc};

use eew_capture::{
    CAPTURE_COMPRESSION_PROFILE_V2, CaptureError, CaptureStorage, CaptureStorageDeletion,
    CaptureStorageDeletionDisposition, CaptureStorageDeletionRequest,
    CaptureStorageExactObjectState, CaptureStorageIdentity, CaptureStorageInventory,
    CaptureStorageInventoryMonitor, CaptureStorageMonitor, CaptureStorageSnapshot,
    FilesystemCaptureStorage,
};
use tempfile::TempDir;

use super::*;
use crate::{
    RT0_DELETION_EXECUTOR_IDENTITY, RT0_REFERENCE_CLOCK_PROFILE_SCHEMA,
    RT0_REFERENCE_HOST_OBSERVATION_SCHEMA, RT0_REFERENCE_HOST_PROFILE_SCHEMA,
    RT0_REFERENCE_HOST_ROLE_IDS, RawCaptureActivation, Rt0ClockMonitorStatus, Rt0DeletionExecutor,
    Rt0DeletionExecutorError, Rt0ReferenceClockObservation, Rt0ReferenceClockProfile,
    Rt0ReferenceHostError, Rt0ReferenceHostObservation, Rt0ReferenceHostProfile,
    Rt0ReferenceRootObservation, Rt0ReferenceRootProfile, Rt0ReferenceStorageRoot,
    ValidatedRt0ReferenceClockProfile, ValidatedRt0ReferenceHostProfile,
    prepare_rt0_format_v2_owner, prepare_rt0_reference_clock_profile,
    prepare_rt0_reference_host_boundary, prepare_rt0_reference_host_observation,
    prepare_rt0_reference_host_profile, verify_raw_capture_activation_bytes,
};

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
    value.host.runtime_identity = RT0_REFERENCE_HOST_ROLE_IDS[0].to_owned();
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
    bind_reference_profiles(&mut value, &test_storage_identity(b"retention").1)?;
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

fn reference_profiles(
    activation: &RawCaptureActivation,
    retention_root_identity_sha256: &str,
) -> Result<
    (
        ValidatedRt0ReferenceHostProfile,
        ValidatedRt0ReferenceClockProfile,
    ),
    Rt0ReferenceHostError,
> {
    let root_identities = [
        activation.host.capture_root_identity_sha256.clone(),
        activation.host.ledger_root_identity_sha256.clone(),
        activation.operations.output_root_identity_sha256.clone(),
        retention_root_identity_sha256.to_owned(),
    ];
    let roots = [
        Rt0ReferenceStorageRoot::Raw,
        Rt0ReferenceStorageRoot::Ledger,
        Rt0ReferenceStorageRoot::Output,
        Rt0ReferenceStorageRoot::Retention,
    ]
    .into_iter()
    .enumerate()
    .map(|(index, root)| Rt0ReferenceRootProfile {
        root,
        root_identity_sha256: root_identities[index].clone(),
        acl_descriptor_sha256: format!("{:064x}", 0x100 + index),
        acl_owner_identity_sha256: format!("{:064x}", 0x200 + index),
        inheritance_protected: true,
        least_privilege_verified: true,
        required_access_verified: true,
        authorized_readers_verified: true,
        unexpected_read_principal_count: 0,
        unexpected_write_principal_count: 0,
    })
    .collect();
    let host = prepare_rt0_reference_host_profile(Rt0ReferenceHostProfile {
        schema_version: RT0_REFERENCE_HOST_PROFILE_SCHEMA.to_owned(),
        profile_id: "rt0-test-reference-host".to_owned(),
        frozen_utc_unix_nanos: activation.identity.frozen_utc_unix_nanos - 4_000_000_000,
        probe_implementation_sha256: hash('4'),
        operating_system: activation.host.operating_system.clone(),
        architecture: activation.host.architecture.clone(),
        filesystem: activation.host.filesystem.clone(),
        mount_options_sha256: activation.host.mount_options_sha256.clone(),
        storage_device_identity_sha256: activation.host.storage_device_identity_sha256.clone(),
        runtime_role_id: activation.host.runtime_identity.clone(),
        runtime_identity_sha256: hash('5'),
        logical_cpu_count: activation.host.logical_cpu_count,
        ram_bytes: activation.host.ram_bytes,
        volume_total_bytes: activation.host.available_bytes.saturating_mul(8),
        allocation_unit_bytes: 4_096,
        roots,
        authorized_reader_role_ids: RT0_REFERENCE_HOST_ROLE_IDS
            .iter()
            .map(|value| (*value).to_owned())
            .collect(),
        maximum_finalized_bytes: activation.limits.maximum_finalized_bytes,
        maximum_staging_bytes: activation.limits.maximum_staging_bytes,
        reserved_operator_bytes: activation.limits.reserved_operator_bytes,
        warning_free_bytes: activation.limits.warning_free_bytes,
        stop_free_bytes: activation.limits.stop_free_bytes,
        required_available_bytes: activation.limits.available_bytes,
        local_fixed_storage: true,
        root_paths_are_non_repository: true,
        root_paths_are_non_sync: true,
        root_paths_are_pairwise_distinct: true,
        reparse_points_absent: true,
        directory_sync_supported: true,
        hard_link_count_supported: true,
        no_clobber_supported: true,
        backup_disabled: true,
        indexing_disabled: true,
        claims: Rt0ClaimLimits::conservative(),
    })?;
    let clock = prepare_rt0_reference_clock_profile(Rt0ReferenceClockProfile {
        schema_version: RT0_REFERENCE_CLOCK_PROFILE_SCHEMA.to_owned(),
        profile_id: "rt0-test-reference-clock".to_owned(),
        frozen_utc_unix_nanos: activation.identity.frozen_utc_unix_nanos - 4_000_000_000,
        probe_implementation_sha256: hash('4'),
        utc_source: activation.clock.utc_source.clone(),
        monotonic_source: activation.clock.monotonic_source.clone(),
        monitor_backend: "injected-test-clock".to_owned(),
        valid_offset_max_micros: activation.clock.valid_offset_max_micros,
        degraded_offset_max_micros: activation.clock.degraded_offset_max_micros,
        stop_offset_micros: activation.clock.stop_offset_micros,
        uncertainty_max_micros: activation.clock.uncertainty_max_micros,
        monitor_interval_millis: activation.clock.monitor_interval_millis,
        holdover_max_millis: activation.clock.holdover_max_millis,
        maximum_observation_gap_millis: activation
            .clock
            .monitor_interval_millis
            .saturating_mul(2)
            .min(activation.clock.holdover_max_millis),
        maximum_cross_domain_delta_micros: 100,
        stop_on_monitor_loss: activation.clock.stop_on_monitor_loss,
        stop_on_sleep_resume: activation.clock.stop_on_sleep_resume,
        claims: Rt0ClaimLimits::conservative(),
    })?;
    Ok((host, clock))
}

fn bind_reference_profiles(
    activation: &mut RawCaptureActivation,
    retention_root_identity_sha256: &str,
) -> Result<(), Rt0ReferenceHostError> {
    let (host, clock) = reference_profiles(activation, retention_root_identity_sha256)?;
    activation.host.profile.sha256 = host.canonical_sha256().to_hex();
    activation.clock.profile.sha256 = clock.canonical_sha256().to_hex();
    Ok(())
}

fn reference_host_boundary(
    activation: &ValidatedRawCaptureActivation,
    control: &ValidatedRt0ControlRegistration,
) -> Result<PreparedRt0ReferenceHostBoundary, Rt0ReferenceHostError> {
    let (host, clock) = reference_profiles(
        activation.record(),
        &control.record().retention_root_identity_sha256,
    )?;
    let observation = |sequence: u64| {
        let host_record = host.record();
        Rt0ReferenceHostObservation {
            schema_version: RT0_REFERENCE_HOST_OBSERVATION_SCHEMA.to_owned(),
            observation_id: format!("rt0-test-host-observation-{sequence}"),
            host_profile_sha256: host.canonical_sha256().to_hex(),
            clock_profile_sha256: clock.canonical_sha256().to_hex(),
            probe_implementation_sha256: host_record.probe_implementation_sha256.clone(),
            probe_evidence_sha256: format!("{:064x}", 0x300 + sequence),
            sequence,
            observed_utc_unix_nanos: activation.record().identity.frozen_utc_unix_nanos
                - i64::try_from(3_u64.saturating_sub(sequence)).unwrap_or(0) * 1_000_000_000,
            observed_monotonic_nanos: sequence * 1_000_000_000,
            operating_system: host_record.operating_system.clone(),
            architecture: host_record.architecture.clone(),
            filesystem: host_record.filesystem.clone(),
            mount_options_sha256: host_record.mount_options_sha256.clone(),
            storage_device_identity_sha256: host_record.storage_device_identity_sha256.clone(),
            runtime_identity_sha256: host_record.runtime_identity_sha256.clone(),
            logical_cpu_count: host_record.logical_cpu_count,
            ram_bytes: host_record.ram_bytes,
            volume_total_bytes: host_record.volume_total_bytes,
            allocation_unit_bytes: host_record.allocation_unit_bytes,
            available_bytes: activation.record().host.available_bytes,
            roots: host_record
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
            root_paths_are_non_sync: true,
            root_paths_are_pairwise_distinct: true,
            reparse_points_absent: true,
            directory_sync_supported: true,
            hard_link_count_supported: true,
            no_clobber_supported: true,
            backup_disabled: true,
            indexing_disabled: true,
            filesystem_quiescent: true,
            probe_failure: None,
            clock: Rt0ReferenceClockObservation {
                status: Rt0ClockMonitorStatus::Synchronized,
                utc_source: clock.record().utc_source.clone(),
                monotonic_source: clock.record().monotonic_source.clone(),
                offset_micros: Some(1),
                uncertainty_micros: Some(1),
                last_success_age_millis: Some(1),
                sleep_resume_generation: 1,
                sleep_resume_observed: false,
            },
            claims: Rt0ClaimLimits::conservative(),
        }
    };
    let first = prepare_rt0_reference_host_observation(observation(1), &host, &clock)?;
    let second = prepare_rt0_reference_host_observation(observation(2), &host, &clock)?;
    prepare_rt0_reference_host_boundary(host, clock, vec![first, second])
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

struct DeletionFixture {
    _raw_dir: TempDir,
    _ledger_dir: TempDir,
    _output_dir: TempDir,
    _retention_dir: TempDir,
    raw: Arc<FilesystemCaptureStorage>,
    output: Arc<FilesystemCaptureStorage>,
    retention: Arc<FilesystemCaptureStorage>,
    authority: PreparedRt0PrecontactAuthority,
    result: ValidatedRt0Result,
    revocation: ValidatedRt0Revocation,
    deletion: ValidatedRt0DeletionRegistration,
    intent: ValidatedRt0DeletionIntent,
    intent_receipt: Rt0ControlArtifactReceipt,
}

fn deletion_fixture() -> Result<DeletionFixture, Box<dyn std::error::Error>> {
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
    let retention_identity = retention
        .storage_identity()
        .ok_or("retention identity absent")?
        .registration_sha256()
        .to_hex();
    bind_reference_profiles(&mut activation_record, &retention_identity)?;
    let activation = verify_raw_capture_activation_bytes(&serde_json::to_vec(&activation_record)?)?;
    let mut control_record = control_record(&activation);
    control_record.retention_root_identity_sha256 = retention_identity;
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
        reference_host_boundary(&activation, &control)?,
    )?;

    let mut objects_and_bytes = vec![
        (Rt0RawObjectKind::Chunk, b"registered chunk bytes".to_vec()),
        (
            Rt0RawObjectKind::Manifest,
            b"registered manifest bytes".to_vec(),
        ),
    ];
    let mut registered = Vec::new();
    for (kind, bytes) in objects_and_bytes.drain(..) {
        let object_hash = sha256(&bytes).to_hex();
        let file_name = match kind {
            Rt0RawObjectKind::Chunk => format!("{object_hash}.eewc"),
            Rt0RawObjectKind::Manifest => format!("{object_hash}.manifest.json"),
        };
        registered.push((
            Rt0RawObjectReference {
                kind,
                file_name,
                sha256: object_hash,
                bytes: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
            },
            bytes,
        ));
    }
    registered.sort_by(|left, right| left.0.file_name.cmp(&right.0.file_name));
    for (object, bytes) in &registered {
        raw.write_immutable(&object.file_name, bytes)?;
    }

    let mut result_record = result_record(&activation, &control);
    result_record.raw_objects = registered
        .iter()
        .map(|(object, _)| object.clone())
        .collect();
    result_record.metrics =
        metrics(u64::try_from(result_record.raw_objects.len()).unwrap_or(u64::MAX));
    let result = prepare_rt0_result(result_record, &activation, &control, None, None, None)?;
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
    let writer =
        Rt0ControlArtifactWriter::new(authority.clone(), output.clone(), retention.clone())?;
    writer.write_result(&result, None, None, None)?;
    writer.write_revocation(&revocation, &result)?;
    writer.write_deletion_registration(&deletion, &result, &revocation, None)?;
    let intent_receipt = writer.write_deletion_intent(&intent, &deletion)?;

    Ok(DeletionFixture {
        _raw_dir: raw_dir,
        _ledger_dir: ledger_dir,
        _output_dir: output_dir,
        _retention_dir: retention_dir,
        raw,
        output,
        retention,
        authority,
        result,
        revocation,
        deletion,
        intent,
        intent_receipt,
    })
}

#[derive(Clone)]
struct FailingDeletionStorage {
    inner: Arc<FilesystemCaptureStorage>,
    fail_file_name: String,
    claim_success_without_deleting: bool,
    inject_unknown_after_deleting: bool,
}

impl CaptureStorageMonitor for FailingDeletionStorage {
    fn snapshot(&self) -> Result<CaptureStorageSnapshot, CaptureError> {
        self.inner.snapshot()
    }
}

impl CaptureStorageInventoryMonitor for FailingDeletionStorage {
    fn inventory_storage_identity(&self) -> Option<CaptureStorageIdentity> {
        self.inner.inventory_storage_identity()
    }

    fn inventory(&self, maximum_objects: usize) -> Result<CaptureStorageInventory, CaptureError> {
        self.inner.inventory(maximum_objects)
    }
}

impl CaptureStorage for FailingDeletionStorage {
    fn storage_identity(&self) -> Option<CaptureStorageIdentity> {
        self.inner.storage_identity()
    }

    fn write_immutable(&self, file_name: &str, bytes: &[u8]) -> Result<(), CaptureError> {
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

impl CaptureStorageDeletion for FailingDeletionStorage {
    fn deletion_storage_identity(&self) -> Option<CaptureStorageIdentity> {
        self.inner.storage_identity()
    }

    fn verify_exact_object(
        &self,
        request: &CaptureStorageDeletionRequest,
    ) -> Result<CaptureStorageExactObjectState, CaptureError> {
        self.inner.verify_exact_object(request)
    }

    fn delete_exact_object(
        &self,
        request: &CaptureStorageDeletionRequest,
    ) -> Result<CaptureStorageDeletionDisposition, CaptureError> {
        if request.file_name() == self.fail_file_name {
            if self.inject_unknown_after_deleting {
                let disposition = self.inner.delete_exact_object(request)?;
                self.inner
                    .write_immutable("injected-after-deletion.bin", b"unexpected")?;
                Ok(disposition)
            } else if self.claim_success_without_deleting {
                Ok(CaptureStorageDeletionDisposition::Deleted)
            } else {
                Err(CaptureError::StorageFailure {
                    operation: "injected_exact_deletion",
                    message: "injected deletion failure".to_owned(),
                })
            }
        } else {
            self.inner.delete_exact_object(request)
        }
    }
}

#[derive(Clone)]
struct FailingTombstoneStorage {
    inner: Arc<FilesystemCaptureStorage>,
}

impl CaptureStorageMonitor for FailingTombstoneStorage {
    fn snapshot(&self) -> Result<CaptureStorageSnapshot, CaptureError> {
        self.inner.snapshot()
    }
}

impl CaptureStorageInventoryMonitor for FailingTombstoneStorage {
    fn inventory_storage_identity(&self) -> Option<CaptureStorageIdentity> {
        self.inner.inventory_storage_identity()
    }

    fn inventory(&self, maximum_objects: usize) -> Result<CaptureStorageInventory, CaptureError> {
        self.inner.inventory(maximum_objects)
    }
}

impl CaptureStorage for FailingTombstoneStorage {
    fn storage_identity(&self) -> Option<CaptureStorageIdentity> {
        self.inner.storage_identity()
    }

    fn write_immutable(&self, file_name: &str, bytes: &[u8]) -> Result<(), CaptureError> {
        if file_name.ends_with(RT0_RETENTION_TOMBSTONE_FILE_SUFFIX) {
            Err(CaptureError::StorageFailure {
                operation: "injected_tombstone_write",
                message: "injected tombstone failure".to_owned(),
            })
        } else {
            self.inner.write_immutable(file_name, bytes)
        }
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

#[test]
fn deletion_executor_removes_only_registered_objects_and_durably_tombstones()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = deletion_fixture()?;
    let executor = Rt0DeletionExecutor::new(
        fixture.authority.clone(),
        fixture.raw.clone(),
        fixture.output.clone(),
        fixture.retention.clone(),
    )?;
    let finalized = fixture.intent.record().created_utc_unix_nanos + 1;
    let receipt = executor.execute(
        &fixture.result,
        &fixture.revocation,
        &fixture.deletion,
        &fixture.intent,
        &fixture.intent_receipt,
        None,
        finalized,
    )?;
    assert_eq!(receipt.executor_identity(), RT0_DELETION_EXECUTOR_IDENTITY);
    assert!(!receipt.provider_contact_performed_by_executor());
    assert_eq!(receipt.attempted_objects(), 2);
    assert_eq!(receipt.deleted_objects(), 2);
    assert_eq!(receipt.already_missing_objects(), 0);
    assert_eq!(receipt.failed_objects(), 0);
    assert_eq!(receipt.not_attempted_objects(), 0);
    assert_eq!(receipt.first_failure_category(), None);
    assert_eq!(
        receipt.tombstone_receipt().kind,
        Rt0ControlArtifactKind::RetentionTombstone
    );
    assert_eq!(receipt.tombstone().record().raw_objects_remaining, 0);
    assert!(!receipt.tombstone().record().incident_required);
    assert!(
        receipt
            .tombstone()
            .record()
            .outcomes
            .iter()
            .all(|outcome| outcome.disposition == Rt0DeletionOutcomeDisposition::Deleted)
    );
    assert!(fixture.raw.list_file_names()?.is_empty());
    assert_eq!(fixture.output.list_file_names()?.len(), 2);
    assert_eq!(fixture.retention.list_file_names()?.len(), 3);

    let repeated = Rt0DeletionExecutor::new(
        fixture.authority.clone(),
        fixture.raw.clone(),
        fixture.output.clone(),
        fixture.retention.clone(),
    )?
    .execute(
        &fixture.result,
        &fixture.revocation,
        &fixture.deletion,
        &fixture.intent,
        &fixture.intent_receipt,
        None,
        finalized + 1,
    );
    assert!(matches!(
        repeated,
        Err(Rt0DeletionExecutorError::AttemptAlreadyFinalized)
    ));
    Ok(())
}

#[test]
fn deletion_executor_refuses_wrong_authority_receipt_and_inventory_without_mutation()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = deletion_fixture()?;
    assert!(matches!(
        Rt0DeletionExecutor::new(
            fixture.authority.clone(),
            fixture.output.clone(),
            fixture.output.clone(),
            fixture.retention.clone(),
        ),
        Err(Rt0DeletionExecutorError::AuthorityMismatch)
    ));

    let mut wrong_receipt = fixture.intent_receipt.clone();
    wrong_receipt.sha256 = hash('0');
    let wrong_receipt_result = Rt0DeletionExecutor::new(
        fixture.authority.clone(),
        fixture.raw.clone(),
        fixture.output.clone(),
        fixture.retention.clone(),
    )?
    .execute(
        &fixture.result,
        &fixture.revocation,
        &fixture.deletion,
        &fixture.intent,
        &wrong_receipt,
        None,
        fixture.intent.record().created_utc_unix_nanos + 1,
    );
    assert!(matches!(
        wrong_receipt_result,
        Err(Rt0DeletionExecutorError::IntentReceiptMismatch)
    ));
    assert_eq!(fixture.raw.list_file_names()?.len(), 2);

    fixture
        .raw
        .write_immutable("unregistered.bin", b"unexpected")?;
    let unknown_inventory_result = Rt0DeletionExecutor::new(
        fixture.authority.clone(),
        fixture.raw.clone(),
        fixture.output.clone(),
        fixture.retention.clone(),
    )?
    .execute(
        &fixture.result,
        &fixture.revocation,
        &fixture.deletion,
        &fixture.intent,
        &fixture.intent_receipt,
        None,
        fixture.intent.record().created_utc_unix_nanos + 1,
    );
    assert!(matches!(
        unknown_inventory_result,
        Err(Rt0DeletionExecutorError::UnexpectedRawInventory)
    ));
    assert_eq!(fixture.raw.list_file_names()?.len(), 3);
    assert_eq!(fixture.retention.list_file_names()?.len(), 2);

    let tampered_fixture = deletion_fixture()?;
    let tampered_name = tampered_fixture.intent.record().raw_inventory[0]
        .file_name
        .clone();
    let tampered_length = usize::try_from(tampered_fixture.intent.record().raw_inventory[0].bytes)?;
    fs::write(
        tampered_fixture._raw_dir.path().join(&tampered_name),
        vec![0x5a; tampered_length],
    )?;
    let tampered_result = Rt0DeletionExecutor::new(
        tampered_fixture.authority.clone(),
        tampered_fixture.raw.clone(),
        tampered_fixture.output.clone(),
        tampered_fixture.retention.clone(),
    )?
    .execute(
        &tampered_fixture.result,
        &tampered_fixture.revocation,
        &tampered_fixture.deletion,
        &tampered_fixture.intent,
        &tampered_fixture.intent_receipt,
        None,
        tampered_fixture.intent.record().created_utc_unix_nanos + 1,
    );
    assert!(matches!(
        tampered_result,
        Err(Rt0DeletionExecutorError::StoragePreflight {
            category: eew_capture::CaptureErrorCategory::Integrity
        })
    ));
    assert_eq!(tampered_fixture.raw.list_file_names()?.len(), 2);
    assert_eq!(tampered_fixture.retention.list_file_names()?.len(), 2);

    let missing_intent_fixture = deletion_fixture()?;
    fs::remove_file(
        missing_intent_fixture
            ._retention_dir
            .path()
            .join(&missing_intent_fixture.intent_receipt.file_name),
    )?;
    let missing_intent_result = Rt0DeletionExecutor::new(
        missing_intent_fixture.authority.clone(),
        missing_intent_fixture.raw.clone(),
        missing_intent_fixture.output.clone(),
        missing_intent_fixture.retention.clone(),
    )?
    .execute(
        &missing_intent_fixture.result,
        &missing_intent_fixture.revocation,
        &missing_intent_fixture.deletion,
        &missing_intent_fixture.intent,
        &missing_intent_fixture.intent_receipt,
        None,
        missing_intent_fixture
            .intent
            .record()
            .created_utc_unix_nanos
            + 1,
    );
    assert!(matches!(
        missing_intent_result,
        Err(Rt0DeletionExecutorError::ReferencedArtifactNotDurable)
    ));
    assert_eq!(missing_intent_fixture.raw.list_file_names()?.len(), 2);
    Ok(())
}

#[test]
fn deletion_executor_stops_after_missing_or_failed_object() -> Result<(), Box<dyn std::error::Error>>
{
    let missing_fixture = deletion_fixture()?;
    let first_name = missing_fixture.intent.record().raw_inventory[0]
        .file_name
        .clone();
    fs::remove_file(missing_fixture._raw_dir.path().join(&first_name))?;
    let missing_receipt = Rt0DeletionExecutor::new(
        missing_fixture.authority.clone(),
        missing_fixture.raw.clone(),
        missing_fixture.output.clone(),
        missing_fixture.retention.clone(),
    )?
    .execute(
        &missing_fixture.result,
        &missing_fixture.revocation,
        &missing_fixture.deletion,
        &missing_fixture.intent,
        &missing_fixture.intent_receipt,
        None,
        missing_fixture.intent.record().created_utc_unix_nanos + 1,
    )?;
    assert_eq!(missing_receipt.attempted_objects(), 1);
    assert_eq!(missing_receipt.already_missing_objects(), 1);
    assert_eq!(missing_receipt.not_attempted_objects(), 1);
    assert_eq!(
        missing_receipt.tombstone().record().raw_objects_remaining,
        1
    );
    assert!(missing_receipt.tombstone().record().incident_required);
    assert_eq!(missing_fixture.raw.list_file_names()?.len(), 1);

    let failed_fixture = deletion_fixture()?;
    let failing_raw = Arc::new(FailingDeletionStorage {
        inner: failed_fixture.raw.clone(),
        fail_file_name: failed_fixture.intent.record().raw_inventory[0]
            .file_name
            .clone(),
        claim_success_without_deleting: false,
        inject_unknown_after_deleting: false,
    });
    let failed_receipt = Rt0DeletionExecutor::new(
        failed_fixture.authority.clone(),
        failing_raw,
        failed_fixture.output.clone(),
        failed_fixture.retention.clone(),
    )?
    .execute(
        &failed_fixture.result,
        &failed_fixture.revocation,
        &failed_fixture.deletion,
        &failed_fixture.intent,
        &failed_fixture.intent_receipt,
        None,
        failed_fixture.intent.record().created_utc_unix_nanos + 1,
    )?;
    assert_eq!(failed_receipt.attempted_objects(), 1);
    assert_eq!(failed_receipt.failed_objects(), 1);
    assert_eq!(failed_receipt.not_attempted_objects(), 1);
    assert_eq!(
        failed_receipt.first_failure_category(),
        Some(eew_capture::CaptureErrorCategory::Storage)
    );
    assert_eq!(failed_receipt.tombstone().record().raw_objects_remaining, 2);
    assert!(failed_receipt.tombstone().record().incident_required);
    assert_eq!(failed_fixture.raw.list_file_names()?.len(), 2);

    let false_success_fixture = deletion_fixture()?;
    let false_success_raw = Arc::new(FailingDeletionStorage {
        inner: false_success_fixture.raw.clone(),
        fail_file_name: false_success_fixture.intent.record().raw_inventory[0]
            .file_name
            .clone(),
        claim_success_without_deleting: true,
        inject_unknown_after_deleting: false,
    });
    let false_success_receipt = Rt0DeletionExecutor::new(
        false_success_fixture.authority.clone(),
        false_success_raw,
        false_success_fixture.output.clone(),
        false_success_fixture.retention.clone(),
    )?
    .execute(
        &false_success_fixture.result,
        &false_success_fixture.revocation,
        &false_success_fixture.deletion,
        &false_success_fixture.intent,
        &false_success_fixture.intent_receipt,
        None,
        false_success_fixture.intent.record().created_utc_unix_nanos + 1,
    )?;
    assert_eq!(false_success_receipt.deleted_objects(), 0);
    assert_eq!(false_success_receipt.failed_objects(), 1);
    assert_eq!(
        false_success_receipt.first_failure_category(),
        Some(eew_capture::CaptureErrorCategory::Integrity)
    );
    assert_eq!(false_success_fixture.raw.list_file_names()?.len(), 2);
    Ok(())
}

#[test]
fn deletion_executor_requires_recovery_when_inventory_changes_during_attempt()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = deletion_fixture()?;
    let mutating_raw = Arc::new(FailingDeletionStorage {
        inner: fixture.raw.clone(),
        fail_file_name: fixture.intent.record().raw_inventory[0].file_name.clone(),
        claim_success_without_deleting: false,
        inject_unknown_after_deleting: true,
    });
    let result = Rt0DeletionExecutor::new(
        fixture.authority.clone(),
        mutating_raw,
        fixture.output.clone(),
        fixture.retention.clone(),
    )?
    .execute(
        &fixture.result,
        &fixture.revocation,
        &fixture.deletion,
        &fixture.intent,
        &fixture.intent_receipt,
        None,
        fixture.intent.record().created_utc_unix_nanos + 1,
    );
    assert!(matches!(
        result,
        Err(Rt0DeletionExecutorError::PostMutationInventoryRecoveryRequired)
    ));
    assert_eq!(
        fixture.raw.list_file_names()?,
        vec!["injected-after-deletion.bin".to_owned()]
    );
    assert_eq!(fixture.retention.list_file_names()?.len(), 2);
    Ok(())
}

#[test]
fn deletion_executor_requires_the_exact_successor_result_and_tombstone_chain()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = deletion_fixture()?;
    let failing_raw = Arc::new(FailingDeletionStorage {
        inner: fixture.raw.clone(),
        fail_file_name: fixture.intent.record().raw_inventory[0].file_name.clone(),
        claim_success_without_deleting: false,
        inject_unknown_after_deleting: false,
    });
    let first_receipt = Rt0DeletionExecutor::new(
        fixture.authority.clone(),
        failing_raw,
        fixture.output.clone(),
        fixture.retention.clone(),
    )?
    .execute(
        &fixture.result,
        &fixture.revocation,
        &fixture.deletion,
        &fixture.intent,
        &fixture.intent_receipt,
        None,
        fixture.intent.record().created_utc_unix_nanos + 1,
    )?;
    let first_tombstone = first_receipt.tombstone().clone();
    assert_eq!(first_tombstone.record().raw_objects_remaining, 2);

    let activation = fixture.authority.activation();
    let control = fixture.authority.control();
    let mut successor_record = fixture.result.record().clone();
    successor_record.revision = 2;
    successor_record.previous_result_sha256 = Some(fixture.result.canonical_sha256().to_hex());
    successor_record.revocation_sha256 = Some(fixture.revocation.canonical_sha256().to_hex());
    successor_record.retention_tombstone_sha256 = Some(first_tombstone.canonical_sha256().to_hex());
    successor_record.metrics = metrics(2);
    let successor = prepare_rt0_result(
        successor_record,
        activation,
        control,
        Some(&fixture.result),
        Some(&fixture.revocation),
        Some(&first_tombstone),
    )?;
    let writer = Rt0ControlArtifactWriter::new(
        fixture.authority.clone(),
        fixture.output.clone(),
        fixture.retention.clone(),
    )?;
    writer.write_result(
        &successor,
        Some(&fixture.result),
        Some(&fixture.revocation),
        Some(&first_tombstone),
    )?;

    let mut second_record = deletion_record(activation, control, &successor, &fixture.revocation)?;
    second_record.deletion_registration_id = "rt0-fr-delete-0002".to_owned();
    second_record.attempt_ordinal = 2;
    second_record.previous_tombstone_sha256 = Some(first_tombstone.canonical_sha256().to_hex());
    second_record.registered_utc_unix_nanos = first_tombstone.record().finalized_utc_unix_nanos + 1;
    let second_deletion = prepare_rt0_deletion_registration(
        second_record,
        activation,
        control,
        &successor,
        &fixture.revocation,
        Some(&first_tombstone),
    )?;
    writer.write_deletion_registration(
        &second_deletion,
        &successor,
        &fixture.revocation,
        Some(&first_tombstone),
    )?;
    let second_intent = prepare_rt0_deletion_intent(
        intent_record(activation, control, &second_deletion),
        activation,
        control,
        &second_deletion,
    )?;
    let second_intent_receipt = writer.write_deletion_intent(&second_intent, &second_deletion)?;

    let missing_previous = Rt0DeletionExecutor::new(
        fixture.authority.clone(),
        fixture.raw.clone(),
        fixture.output.clone(),
        fixture.retention.clone(),
    )?
    .execute(
        &successor,
        &fixture.revocation,
        &second_deletion,
        &second_intent,
        &second_intent_receipt,
        None,
        second_intent.record().created_utc_unix_nanos + 1,
    );
    assert!(matches!(
        missing_previous,
        Err(Rt0DeletionExecutorError::ArtifactBindingMismatch)
    ));
    assert_eq!(fixture.raw.list_file_names()?.len(), 2);

    let second_receipt = Rt0DeletionExecutor::new(
        fixture.authority.clone(),
        fixture.raw.clone(),
        fixture.output.clone(),
        fixture.retention.clone(),
    )?
    .execute(
        &successor,
        &fixture.revocation,
        &second_deletion,
        &second_intent,
        &second_intent_receipt,
        Some(&first_tombstone),
        second_intent.record().created_utc_unix_nanos + 1,
    )?;
    assert_eq!(second_receipt.deleted_objects(), 2);
    assert_eq!(
        second_receipt.tombstone().record().deletion_attempt_ordinal,
        2
    );
    assert_eq!(second_receipt.tombstone().record().raw_objects_remaining, 0);
    assert!(fixture.raw.list_file_names()?.is_empty());
    Ok(())
}

#[test]
fn deletion_executor_never_claims_success_when_tombstone_write_fails()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = deletion_fixture()?;
    let failing_retention = Arc::new(FailingTombstoneStorage {
        inner: fixture.retention.clone(),
    });
    let result = Rt0DeletionExecutor::new(
        fixture.authority.clone(),
        fixture.raw.clone(),
        fixture.output.clone(),
        failing_retention,
    )?
    .execute(
        &fixture.result,
        &fixture.revocation,
        &fixture.deletion,
        &fixture.intent,
        &fixture.intent_receipt,
        None,
        fixture.intent.record().created_utc_unix_nanos + 1,
    );
    assert!(matches!(
        result,
        Err(Rt0DeletionExecutorError::TombstoneDurabilityUnknown)
    ));
    assert!(fixture.raw.list_file_names()?.is_empty());
    assert_eq!(fixture.retention.list_file_names()?.len(), 2);

    let recovered = Rt0DeletionExecutor::new(
        fixture.authority.clone(),
        fixture.raw.clone(),
        fixture.output.clone(),
        fixture.retention.clone(),
    )?
    .execute(
        &fixture.result,
        &fixture.revocation,
        &fixture.deletion,
        &fixture.intent,
        &fixture.intent_receipt,
        None,
        fixture.intent.record().created_utc_unix_nanos + 2,
    )?;
    assert_eq!(recovered.already_missing_objects(), 1);
    assert_eq!(recovered.not_attempted_objects(), 1);
    assert_eq!(recovered.tombstone().record().raw_objects_remaining, 1);
    assert!(recovered.tombstone().record().incident_required);
    Ok(())
}

#[test]
fn deletion_executor_validates_time_before_mutation_and_marks_late_completion()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = deletion_fixture()?;
    let invalid_time = Rt0DeletionExecutor::new(
        fixture.authority.clone(),
        fixture.raw.clone(),
        fixture.output.clone(),
        fixture.retention.clone(),
    )?
    .execute(
        &fixture.result,
        &fixture.revocation,
        &fixture.deletion,
        &fixture.intent,
        &fixture.intent_receipt,
        None,
        fixture.intent.record().created_utc_unix_nanos - 1,
    );
    assert!(matches!(
        invalid_time,
        Err(Rt0DeletionExecutorError::InvalidFinalizationTime)
    ));
    assert_eq!(fixture.raw.list_file_names()?.len(), 2);

    let late = Rt0DeletionExecutor::new(
        fixture.authority.clone(),
        fixture.raw.clone(),
        fixture.output.clone(),
        fixture.retention.clone(),
    )?
    .execute(
        &fixture.result,
        &fixture.revocation,
        &fixture.deletion,
        &fixture.intent,
        &fixture.intent_receipt,
        None,
        fixture.deletion.record().deletion_deadline_utc_unix_nanos + 1,
    )?;
    assert_eq!(late.deleted_objects(), 2);
    assert_eq!(late.tombstone().record().raw_objects_remaining, 0);
    assert!(late.tombstone().record().incident_required);
    assert!(!late.tombstone().record().new_deletion_registration_required);
    Ok(())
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
    let reference_host = reference_host_boundary(&activation, &control)?;
    assert!(
        prepare_rt0_precontact_authority(
            activation.clone(),
            control.clone(),
            runtime_binding(&activation, &control),
            mismatched_roots,
            reference_host.clone(),
        )
        .is_err()
    );
    let authority = prepare_rt0_precontact_authority(
        activation.clone(),
        control.clone(),
        runtime_binding(&activation, &control),
        roots()?,
        reference_host,
    )?;
    assert!(!authority.provider_contacted());
    assert!(!authority.reference_host().provider_contacted());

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
    let observed_hashes = [
        control.canonical_sha256().to_hex(),
        result.canonical_sha256().to_hex(),
        revocation.canonical_sha256().to_hex(),
        deletion.canonical_sha256().to_hex(),
        intent.canonical_sha256().to_hex(),
        tombstone.canonical_sha256().to_hex(),
        successor.canonical_sha256().to_hex(),
    ];
    assert_eq!(
        observed_hashes,
        [
            "aa57fa5f4b8f3e6239d84f2746763263f5fd3e67d430191f8a615aac363d74f3",
            "f5ac7a37c4a9429040814777ae68ea3382641a76818b1ce9f47d9a8488432ce2",
            "655d444b7fef92841e50195f048a456738a55408d816d83a68dba9b2e3e5e704",
            "f92c8ceb2b5af61e6000be9d4935f85b4df19e16ef530baed22af8562998998e",
            "0703746467d3864c76da549e769285d6407b0d760ee3d058d54b168f3a9f956f",
            "2da37a46ea5a77892615986f53234babe2f341e74a27788c91cf35db8f1ac268",
            "c6f9ec9585381134aeaf88b0678efa1af1a7b1d4f76c45dbdb4f8c3730a7b305",
        ]
    );
    Ok(())
}

#[test]
fn precontact_authority_rejects_host_fact_drift_behind_a_stale_profile_hash()
-> Result<(), Box<dyn std::error::Error>> {
    let mut record = activation_record()?;
    record.host.operating_system.push_str(" changed");
    let activation = verify_raw_capture_activation_bytes(&serde_json::to_vec(&record)?)?;
    let control = control(&activation)?;
    let reference_host = reference_host_boundary(&activation, &control)?;
    assert!(
        prepare_rt0_precontact_authority(
            activation.clone(),
            control.clone(),
            runtime_binding(&activation, &control),
            roots()?,
            reference_host,
        )
        .is_err()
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
    let retention_identity = retention
        .storage_identity()
        .ok_or("retention identity absent")?
        .registration_sha256()
        .to_hex();
    bind_reference_profiles(&mut activation_record, &retention_identity)?;
    let activation = verify_raw_capture_activation_bytes(&serde_json::to_vec(&activation_record)?)?;
    let mut control_record = control_record(&activation);
    control_record.retention_root_identity_sha256 = retention_identity;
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
        reference_host_boundary(&activation, &control)?,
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

#[test]
fn rt0_format2_owner_consumes_exact_authority_without_constructing_a_provider()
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
    activation_record.limits.maximum_records = POLICY_RECORDS;
    activation_record.limits.maximum_original_payload_bytes = POLICY_ORIGINAL_BYTES;
    activation_record.limits.maximum_finalized_bytes = POLICY_FINALIZED_BYTES;
    activation_record.limits.maximum_temporary_bytes = POLICY_TEMPORARY_BYTES;
    activation_record.limits.maximum_file_count = POLICY_FILE_COUNT;
    activation_record.limits.maximum_staging_bytes = POLICY_STAGING_BYTES;
    activation_record.limits.warning_free_bytes = POLICY_WARNING_FREE_BYTES;
    activation_record.limits.stop_free_bytes = POLICY_STOP_FREE_BYTES;
    activation_record.limits.reserved_operator_bytes = POLICY_OPERATOR_RESERVE_BYTES;
    activation_record.limits.available_bytes = POLICY_REQUIRED_AVAILABLE_BYTES;
    activation_record.host.available_bytes = POLICY_REQUIRED_AVAILABLE_BYTES;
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
    let retention_identity = retention
        .storage_identity()
        .ok_or("retention identity absent")?
        .registration_sha256()
        .to_hex();
    bind_reference_profiles(&mut activation_record, &retention_identity)?;
    let activation = verify_raw_capture_activation_bytes(&serde_json::to_vec(&activation_record)?)?;
    let mut control_record = control_record(&activation);
    control_record.retention_root_identity_sha256 = retention_identity;
    let control = prepare_rt0_control_registration(control_record, &activation)?;
    let storage_roots = Rt0StorageRootIdentities::new(
        raw.storage_identity().ok_or("raw identity absent")?,
        ledger.storage_identity().ok_or("ledger identity absent")?,
        output.storage_identity().ok_or("output identity absent")?,
        retention
            .storage_identity()
            .ok_or("retention identity absent")?,
    )?;
    let reference_host = reference_host_boundary(&activation, &control)?;
    let authority = prepare_rt0_precontact_authority(
        activation.clone(),
        control.clone(),
        runtime_binding(&activation, &control),
        storage_roots,
        reference_host.clone(),
    )?;
    let duplicate_authority = prepare_rt0_precontact_authority(
        activation,
        control,
        runtime_binding(authority.activation(), authority.control()),
        storage_roots,
        reference_host,
    )?;

    let prepared = prepare_rt0_format_v2_owner(
        authority,
        raw.clone(),
        raw.clone(),
        raw.clone(),
        ledger.clone(),
    )?;
    assert!(!prepared.provider_contacted());
    assert_eq!(prepared.limits().maximum_chunks(), 24);
    let mut owner = prepared.begin_registered_live_boundary(1_000_000)?;
    assert!(
        owner
            .registration()
            .capture()
            .execution_context()
            .provider_contacted()
    );
    assert_eq!(
        owner.registration().capture().endpoint().as_str(),
        "seedlink3+plaintext://rtserve.resif.fr:18000"
    );
    assert!(raw.list_file_names()?.is_empty());
    assert_eq!(ledger.list_file_names()?.len(), 1);

    let duplicate = prepare_rt0_format_v2_owner(
        duplicate_authority,
        raw.clone(),
        raw.clone(),
        raw.clone(),
        ledger.clone(),
    )?;
    assert!(duplicate.begin_registered_live_boundary(1_000_001).is_err());
    let finalization = owner.finalize_normal(1_000_002)?;
    assert!(finalization.provider_contacted);
    assert_eq!(finalization.record_count, 0);
    assert!(raw.list_file_names()?.is_empty());
    assert_eq!(ledger.list_file_names()?.len(), 2);
    Ok(())
}
