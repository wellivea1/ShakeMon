use std::{collections::BTreeMap, sync::Arc};

use eew_capture::{
    CaptureError, CaptureErrorCategory, CaptureStorageDeletion, CaptureStorageDeletionDisposition,
    CaptureStorageDeletionRequest, CaptureStorageEvidence, CaptureStorageExactObjectState,
    CaptureStorageIdentity, CaptureStorageInventory, CaptureStorageInventoryObjectKind,
};
use eew_domain::ContentHash;
use thiserror::Error;

use crate::rt0_control::{
    MAX_RT0_CONTROL_ARTIFACT_BYTES, MAX_RT0_RAW_OBJECTS, PreparedRt0PrecontactAuthority,
    RT0_CONTROL_RECEIPT_SCHEMA, Rt0ClaimLimits, Rt0ControlArtifactKind, Rt0ControlArtifactReceipt,
    Rt0ControlArtifactWriter, Rt0DeletionIntent, Rt0DeletionOutcome, Rt0DeletionOutcomeDisposition,
    Rt0RetentionTombstone, ValidatedRt0DeletionIntent, ValidatedRt0DeletionRegistration,
    ValidatedRt0Result, ValidatedRt0RetentionTombstone, ValidatedRt0Revocation,
    prepare_rt0_deletion_intent, prepare_rt0_deletion_registration,
    prepare_rt0_retention_tombstone, verify_rt0_retention_tombstone_bytes,
};

/// Stable identity of the intent-bound single-object executor.
pub const RT0_DELETION_EXECUTOR_IDENTITY: &str = "eew.rt0-deletion-executor/1";

/// Maximum immediate objects admitted in an output or retention evidence root.
pub const MAX_RT0_DELETION_EVIDENCE_OBJECTS: usize = 256;

/// One completed, tombstone-durable deletion attempt.
#[derive(Clone)]
pub struct Rt0DeletionExecutionReceipt {
    tombstone: ValidatedRt0RetentionTombstone,
    tombstone_receipt: Rt0ControlArtifactReceipt,
    attempted_objects: u64,
    deleted_objects: u64,
    already_missing_objects: u64,
    failed_objects: u64,
    not_attempted_objects: u64,
    first_failure_category: Option<CaptureErrorCategory>,
}

impl Rt0DeletionExecutionReceipt {
    #[must_use]
    pub const fn executor_identity(&self) -> &'static str {
        RT0_DELETION_EXECUTOR_IDENTITY
    }

    #[must_use]
    pub const fn tombstone(&self) -> &ValidatedRt0RetentionTombstone {
        &self.tombstone
    }

    #[must_use]
    pub const fn tombstone_receipt(&self) -> &Rt0ControlArtifactReceipt {
        &self.tombstone_receipt
    }

    #[must_use]
    pub const fn attempted_objects(&self) -> u64 {
        self.attempted_objects
    }

    #[must_use]
    pub const fn deleted_objects(&self) -> u64 {
        self.deleted_objects
    }

    #[must_use]
    pub const fn already_missing_objects(&self) -> u64 {
        self.already_missing_objects
    }

    #[must_use]
    pub const fn failed_objects(&self) -> u64 {
        self.failed_objects
    }

    #[must_use]
    pub const fn not_attempted_objects(&self) -> u64 {
        self.not_attempted_objects
    }

    /// Stable category of the first storage or absence-verification failure.
    #[must_use]
    pub const fn first_failure_category(&self) -> Option<CaptureErrorCategory> {
        self.first_failure_category
    }

    /// The executor has no provider interface and never performs contact. This
    /// does not reinterpret the separately validated run's contact accounting.
    #[must_use]
    pub const fn provider_contact_performed_by_executor(&self) -> bool {
        false
    }
}

/// Intent-bound owner of the only raw-mutation capability in RT0 groundwork.
///
/// The value is consumed by one attempt. It has no transport, timer, recursive
/// cleanup, configuration selection, or ledger-mutation interface.
pub struct Rt0DeletionExecutor {
    authority: PreparedRt0PrecontactAuthority,
    raw: Arc<dyn CaptureStorageDeletion>,
    output: Arc<dyn CaptureStorageEvidence>,
    retention: Arc<dyn CaptureStorageEvidence>,
    writer: Rt0ControlArtifactWriter,
}

impl Rt0DeletionExecutor {
    pub fn new(
        authority: PreparedRt0PrecontactAuthority,
        raw: Arc<dyn CaptureStorageDeletion>,
        output: Arc<dyn CaptureStorageEvidence>,
        retention: Arc<dyn CaptureStorageEvidence>,
    ) -> Result<Self, Rt0DeletionExecutorError> {
        let roots = authority.storage_roots();
        require_exact_storage_identity(
            raw.deletion_storage_identity(),
            raw.inventory_storage_identity(),
            roots.raw(),
        )?;
        require_exact_storage_identity(
            output.storage_identity(),
            output.inventory_storage_identity(),
            roots.output(),
        )?;
        require_exact_storage_identity(
            retention.storage_identity(),
            retention.inventory_storage_identity(),
            roots.retention(),
        )?;
        let writer =
            Rt0ControlArtifactWriter::new(authority.clone(), output.clone(), retention.clone())
                .map_err(|_| Rt0DeletionExecutorError::AuthorityMismatch)?;
        Ok(Self {
            authority,
            raw,
            output,
            retention,
            writer,
        })
    }

    /// Executes one exact registered attempt and returns only after its
    /// tombstone has been immutably written and read back.
    #[allow(clippy::too_many_arguments)]
    pub fn execute(
        self,
        result: &ValidatedRt0Result,
        revocation: &ValidatedRt0Revocation,
        deletion: &ValidatedRt0DeletionRegistration,
        intent: &ValidatedRt0DeletionIntent,
        intent_receipt: &Rt0ControlArtifactReceipt,
        previous_tombstone: Option<&ValidatedRt0RetentionTombstone>,
        finalized_utc_unix_nanos: i64,
    ) -> Result<Rt0DeletionExecutionReceipt, Rt0DeletionExecutorError> {
        let activation = self.authority.activation();
        let control = self.authority.control();
        let revalidated_deletion = prepare_rt0_deletion_registration(
            deletion.record().clone(),
            activation,
            control,
            result,
            revocation,
            previous_tombstone,
        )
        .map_err(|_| Rt0DeletionExecutorError::ArtifactBindingMismatch)?;
        if &revalidated_deletion != deletion {
            return Err(Rt0DeletionExecutorError::ArtifactBindingMismatch);
        }
        let revalidated_intent =
            prepare_rt0_deletion_intent(intent.record().clone(), activation, control, deletion)
                .map_err(|_| Rt0DeletionExecutorError::ArtifactBindingMismatch)?;
        if &revalidated_intent != intent {
            return Err(Rt0DeletionExecutorError::ArtifactBindingMismatch);
        }
        if finalized_utc_unix_nanos <= 0
            || finalized_utc_unix_nanos < intent.record().created_utc_unix_nanos
        {
            return Err(Rt0DeletionExecutorError::InvalidFinalizationTime);
        }

        let result_file_name = if result.record().revision == 1 {
            control.record().machine_result_file_name.clone()
        } else {
            content_addressed_name(
                result.canonical_sha256(),
                &control.record().result_revision_file_suffix,
            )
        };
        let revocation_file_name = control.record().revocation_file_name.clone();
        let deletion_file_name = content_addressed_name(
            deletion.canonical_sha256(),
            &control.record().deletion_registration_file_suffix,
        );
        let intent_file_name = content_addressed_name(
            intent.canonical_sha256(),
            &control.record().deletion_intent_file_suffix,
        );
        verify_intent_receipt(intent_receipt, intent, &intent_file_name)?;

        let output_inventory = inventory_evidence(self.output.as_ref())?;
        require_durable_artifact(
            self.output.as_ref(),
            &output_inventory,
            &result_file_name,
            result.canonical_bytes(),
        )?;
        require_durable_artifact(
            self.output.as_ref(),
            &output_inventory,
            &revocation_file_name,
            revocation.canonical_bytes(),
        )?;
        let retention_inventory = inventory_evidence(self.retention.as_ref())?;
        require_durable_artifact(
            self.retention.as_ref(),
            &retention_inventory,
            &deletion_file_name,
            deletion.canonical_bytes(),
        )?;
        require_durable_artifact(
            self.retention.as_ref(),
            &retention_inventory,
            &intent_file_name,
            intent.canonical_bytes(),
        )?;
        refuse_existing_tombstone(
            self.retention.as_ref(),
            &retention_inventory,
            activation,
            control,
            deletion,
            intent,
            result,
        )?;

        let requests = prepare_raw_preflight(self.raw.as_ref(), intent.record())?;
        let mut outcomes = Vec::with_capacity(requests.len());
        let mut stopped = false;
        let mut attempted_objects = 0_u64;
        let mut deleted_objects = 0_u64;
        let mut already_missing_objects = 0_u64;
        let mut failed_objects = 0_u64;
        let mut not_attempted_objects = 0_u64;
        let mut first_failure_category = None;
        for (object, request) in intent.record().raw_inventory.iter().zip(&requests) {
            let disposition = if stopped {
                not_attempted_objects = checked_increment(not_attempted_objects)?;
                Rt0DeletionOutcomeDisposition::NotAttemptedAfterFailure
            } else {
                attempted_objects = checked_increment(attempted_objects)?;
                match self.raw.delete_exact_object(request) {
                    Ok(disposition) => match self.raw.verify_exact_object(request) {
                        Ok(CaptureStorageExactObjectState::Missing) => match disposition {
                            CaptureStorageDeletionDisposition::Deleted => {
                                deleted_objects = checked_increment(deleted_objects)?;
                                Rt0DeletionOutcomeDisposition::Deleted
                            }
                            CaptureStorageDeletionDisposition::AlreadyMissing => {
                                already_missing_objects =
                                    checked_increment(already_missing_objects)?;
                                stopped = true;
                                Rt0DeletionOutcomeDisposition::AlreadyMissing
                            }
                        },
                        Ok(CaptureStorageExactObjectState::Present) => {
                            first_failure_category = Some(CaptureErrorCategory::Integrity);
                            failed_objects = checked_increment(failed_objects)?;
                            stopped = true;
                            Rt0DeletionOutcomeDisposition::Failed
                        }
                        Err(error) => {
                            first_failure_category = Some(error.category());
                            failed_objects = checked_increment(failed_objects)?;
                            stopped = true;
                            Rt0DeletionOutcomeDisposition::Failed
                        }
                    },
                    Err(error) => {
                        first_failure_category = Some(error.category());
                        failed_objects = checked_increment(failed_objects)?;
                        stopped = true;
                        Rt0DeletionOutcomeDisposition::Failed
                    }
                }
            };
            outcomes.push(Rt0DeletionOutcome {
                object: object.clone(),
                disposition,
            });
        }
        verify_post_attempt_inventory(self.raw.as_ref(), &outcomes, &requests)?;
        let raw_objects_remaining = failed_objects
            .checked_add(not_attempted_objects)
            .ok_or(Rt0DeletionExecutorError::CountOverflow)?;
        let incident_required = stopped
            || finalized_utc_unix_nanos > deletion.record().deletion_deadline_utc_unix_nanos;
        let tombstone_record = Rt0RetentionTombstone {
            schema_version: crate::RT0_RETENTION_TOMBSTONE_SCHEMA.to_owned(),
            deletion_registration_id: deletion.record().deletion_registration_id.clone(),
            deletion_attempt_ordinal: deletion.record().attempt_ordinal,
            deletion_registration_sha256: deletion.canonical_sha256().to_hex(),
            deletion_intent_sha256: intent.canonical_sha256().to_hex(),
            activation_registration_id: activation.registration_id().to_owned(),
            activation_sha256: activation.canonical_sha256().to_hex(),
            control_registration_id: control.record().control_registration_id.clone(),
            control_registration_sha256: control.canonical_sha256().to_hex(),
            finalized_utc_unix_nanos,
            operations_actor_named_identity: deletion
                .record()
                .operations_actor_named_identity
                .clone(),
            data_provenance_actor_named_identity: deletion
                .record()
                .data_provenance_actor_named_identity
                .clone(),
            reason: deletion.record().reason,
            outcomes,
            raw_objects_remaining,
            incident_required,
            new_deletion_registration_required: raw_objects_remaining > 0,
            secure_erasure_claimed: false,
            prior_result_sha256: result.canonical_sha256().to_hex(),
            claims: Rt0ClaimLimits::conservative(),
        };
        let tombstone = prepare_rt0_retention_tombstone(
            tombstone_record,
            activation,
            control,
            deletion,
            intent,
            result,
        )
        .map_err(|_| Rt0DeletionExecutorError::TombstoneConstructionFailed)?;
        let tombstone_receipt = self
            .writer
            .write_retention_tombstone(&tombstone, deletion, intent, result)
            .map_err(|_| Rt0DeletionExecutorError::TombstoneDurabilityUnknown)?;
        Ok(Rt0DeletionExecutionReceipt {
            tombstone,
            tombstone_receipt,
            attempted_objects,
            deleted_objects,
            already_missing_objects,
            failed_objects,
            not_attempted_objects,
            first_failure_category,
        })
    }
}

fn require_exact_storage_identity(
    storage: Option<CaptureStorageIdentity>,
    inventory: Option<CaptureStorageIdentity>,
    expected: CaptureStorageIdentity,
) -> Result<(), Rt0DeletionExecutorError> {
    if storage == Some(expected) && inventory == Some(expected) {
        Ok(())
    } else {
        Err(Rt0DeletionExecutorError::AuthorityMismatch)
    }
}

fn inventory_evidence(
    storage: &dyn CaptureStorageEvidence,
) -> Result<CaptureStorageInventory, Rt0DeletionExecutorError> {
    let inventory = storage
        .inventory(MAX_RT0_DELETION_EVIDENCE_OBJECTS)
        .map_err(storage_preflight_error)?;
    if inventory
        .objects()
        .iter()
        .any(|object| object.kind() != CaptureStorageInventoryObjectKind::Finalized)
    {
        return Err(Rt0DeletionExecutorError::UnsafeEvidenceInventory);
    }
    Ok(inventory)
}

fn require_durable_artifact(
    storage: &dyn CaptureStorageEvidence,
    inventory: &CaptureStorageInventory,
    file_name: &str,
    expected_bytes: &[u8],
) -> Result<(), Rt0DeletionExecutorError> {
    let expected_length = u64::try_from(expected_bytes.len())
        .map_err(|_| Rt0DeletionExecutorError::ReferencedArtifactNotDurable)?;
    if expected_length == 0 || expected_length > MAX_RT0_CONTROL_ARTIFACT_BYTES as u64 {
        return Err(Rt0DeletionExecutorError::ReferencedArtifactNotDurable);
    }
    let Some(object) = inventory
        .objects()
        .iter()
        .find(|object| object.file_name() == file_name)
    else {
        return Err(Rt0DeletionExecutorError::ReferencedArtifactNotDurable);
    };
    if object.kind() != CaptureStorageInventoryObjectKind::Finalized
        || object.size_bytes() != expected_length
    {
        return Err(Rt0DeletionExecutorError::ReferencedArtifactNotDurable);
    }
    let observed = storage
        .read(file_name)
        .map_err(|_| Rt0DeletionExecutorError::ReferencedArtifactNotDurable)?;
    if observed != expected_bytes {
        return Err(Rt0DeletionExecutorError::ReferencedArtifactNotDurable);
    }
    Ok(())
}

fn verify_intent_receipt(
    receipt: &Rt0ControlArtifactReceipt,
    intent: &ValidatedRt0DeletionIntent,
    expected_file_name: &str,
) -> Result<(), Rt0DeletionExecutorError> {
    let expected_bytes = u64::try_from(intent.canonical_bytes().len())
        .map_err(|_| Rt0DeletionExecutorError::IntentReceiptMismatch)?;
    if receipt.schema_version != RT0_CONTROL_RECEIPT_SCHEMA
        || receipt.kind != Rt0ControlArtifactKind::DeletionIntent
        || receipt.file_name != expected_file_name
        || receipt.sha256 != intent.canonical_sha256().to_hex()
        || receipt.bytes != expected_bytes
    {
        return Err(Rt0DeletionExecutorError::IntentReceiptMismatch);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn refuse_existing_tombstone(
    storage: &dyn CaptureStorageEvidence,
    inventory: &CaptureStorageInventory,
    activation: &crate::ValidatedRawCaptureActivation,
    control: &crate::ValidatedRt0ControlRegistration,
    deletion: &ValidatedRt0DeletionRegistration,
    intent: &ValidatedRt0DeletionIntent,
    result: &ValidatedRt0Result,
) -> Result<(), Rt0DeletionExecutorError> {
    let suffix = &control.record().tombstone_file_suffix;
    for object in inventory
        .objects()
        .iter()
        .filter(|object| object.file_name().ends_with(suffix))
    {
        if object.size_bytes() == 0 || object.size_bytes() > MAX_RT0_CONTROL_ARTIFACT_BYTES as u64 {
            return Err(Rt0DeletionExecutorError::UnsafeEvidenceInventory);
        }
        let bytes = storage
            .read(object.file_name())
            .map_err(|_| Rt0DeletionExecutorError::UnsafeEvidenceInventory)?;
        let value: serde_json::Value = serde_json::from_slice(&bytes)
            .map_err(|_| Rt0DeletionExecutorError::UnsafeEvidenceInventory)?;
        if value
            .get("deletion_intent_sha256")
            .and_then(serde_json::Value::as_str)
            == Some(intent.canonical_sha256().to_hex().as_str())
        {
            if verify_rt0_retention_tombstone_bytes(
                &bytes, activation, control, deletion, intent, result,
            )
            .is_ok()
            {
                return Err(Rt0DeletionExecutorError::AttemptAlreadyFinalized);
            }
            return Err(Rt0DeletionExecutorError::UnsafeEvidenceInventory);
        }
    }
    Ok(())
}

fn prepare_raw_preflight(
    raw: &dyn CaptureStorageDeletion,
    intent: &Rt0DeletionIntent,
) -> Result<Vec<CaptureStorageDeletionRequest>, Rt0DeletionExecutorError> {
    let mut requests = Vec::with_capacity(intent.raw_inventory.len());
    for object in &intent.raw_inventory {
        let hash = ContentHash::from_hex(&object.sha256)
            .map_err(|_| Rt0DeletionExecutorError::ArtifactBindingMismatch)?;
        let request =
            CaptureStorageDeletionRequest::new(object.file_name.clone(), object.bytes, hash)
                .map_err(storage_preflight_error)?;
        requests.push(request);
    }
    if requests.len() > MAX_RT0_RAW_OBJECTS {
        return Err(Rt0DeletionExecutorError::UnexpectedRawInventory);
    }
    let registered: BTreeMap<_, _> = intent
        .raw_inventory
        .iter()
        .zip(&requests)
        .map(|(object, request)| (object.file_name.as_str(), (request, object.bytes)))
        .collect();
    let inventory = raw
        .inventory(MAX_RT0_RAW_OBJECTS)
        .map_err(storage_preflight_error)?;
    for observed in inventory.objects() {
        if observed.kind() != CaptureStorageInventoryObjectKind::Finalized {
            return Err(Rt0DeletionExecutorError::UnexpectedRawInventory);
        }
        let Some((request, expected_bytes)) = registered.get(observed.file_name()) else {
            return Err(Rt0DeletionExecutorError::UnexpectedRawInventory);
        };
        if observed.size_bytes() != *expected_bytes {
            return Err(Rt0DeletionExecutorError::RawObjectMismatch);
        }
        match raw
            .verify_exact_object(request)
            .map_err(storage_preflight_error)?
        {
            CaptureStorageExactObjectState::Present => {}
            CaptureStorageExactObjectState::Missing => {
                return Err(Rt0DeletionExecutorError::RawObjectMismatch);
            }
        }
    }
    Ok(requests)
}

fn content_addressed_name(hash: ContentHash, suffix: &str) -> String {
    format!("{}{suffix}", hash.to_hex())
}

fn verify_post_attempt_inventory(
    raw: &dyn CaptureStorageDeletion,
    outcomes: &[Rt0DeletionOutcome],
    requests: &[CaptureStorageDeletionRequest],
) -> Result<(), Rt0DeletionExecutorError> {
    let remaining: BTreeMap<_, _> = outcomes
        .iter()
        .zip(requests)
        .filter(|(outcome, _)| {
            matches!(
                outcome.disposition,
                Rt0DeletionOutcomeDisposition::Failed
                    | Rt0DeletionOutcomeDisposition::NotAttemptedAfterFailure
            )
        })
        .map(|(outcome, request)| (outcome.object.file_name.as_str(), request))
        .collect();
    let inventory = raw
        .inventory(MAX_RT0_RAW_OBJECTS)
        .map_err(|_| Rt0DeletionExecutorError::PostMutationInventoryRecoveryRequired)?;
    for observed in inventory.objects() {
        if observed.kind() != CaptureStorageInventoryObjectKind::Finalized {
            return Err(Rt0DeletionExecutorError::PostMutationInventoryRecoveryRequired);
        }
        let Some(request) = remaining.get(observed.file_name()) else {
            return Err(Rt0DeletionExecutorError::PostMutationInventoryRecoveryRequired);
        };
        if observed.size_bytes() != request.expected_bytes()
            || !matches!(
                raw.verify_exact_object(request),
                Ok(CaptureStorageExactObjectState::Present)
            )
        {
            return Err(Rt0DeletionExecutorError::PostMutationInventoryRecoveryRequired);
        }
    }
    Ok(())
}

fn checked_increment(value: u64) -> Result<u64, Rt0DeletionExecutorError> {
    value
        .checked_add(1)
        .ok_or(Rt0DeletionExecutorError::CountOverflow)
}

fn storage_preflight_error(error: CaptureError) -> Rt0DeletionExecutorError {
    Rt0DeletionExecutorError::StoragePreflight {
        category: error.category(),
    }
}

/// Fail-closed RT0 deletion-attempt error with no local path or raw name.
#[derive(Debug, Error)]
pub enum Rt0DeletionExecutorError {
    #[error("RT0 deletion executor storage identities differ from prepared authority")]
    AuthorityMismatch,
    #[error("RT0 deletion artifacts do not form the registered immediate chain")]
    ArtifactBindingMismatch,
    #[error("RT0 deletion intent receipt differs from the exact durable intent")]
    IntentReceiptMismatch,
    #[error("RT0 deletion referenced artifact is absent, changed, or not durable")]
    ReferencedArtifactNotDurable,
    #[error("RT0 deletion evidence root contains a temporary or unsafe object")]
    UnsafeEvidenceInventory,
    #[error("RT0 deletion raw inventory contains an unregistered or temporary object")]
    UnexpectedRawInventory,
    #[error("RT0 deletion raw object differs from its registered length or hash")]
    RawObjectMismatch,
    #[error("RT0 deletion finalization time precedes the durable intent")]
    InvalidFinalizationTime,
    #[error("RT0 deletion attempt already has a valid immutable tombstone")]
    AttemptAlreadyFinalized,
    #[error("RT0 deletion storage preflight failed in category {category:?}")]
    StoragePreflight { category: CaptureErrorCategory },
    #[error("RT0 deletion outcome count overflowed u64")]
    CountOverflow,
    #[error(
        "RT0 deletion post-attempt inventory is inconsistent after raw state may have changed; recovery is required"
    )]
    PostMutationInventoryRecoveryRequired,
    #[error(
        "RT0 deletion tombstone construction failed after raw state may have changed; recovery is required"
    )]
    TombstoneConstructionFailed,
    #[error("RT0 deletion changed raw state but tombstone durability is unknown")]
    TombstoneDurabilityUnknown,
}
