//! Versioned, acknowledged acquisition-continuity commands.
//!
//! This module is a neutral downstream barrier. It does not activate waveform,
//! station, detector, event, ground-motion, policy, or alert processing. A
//! bounded set of explicitly registered consumers receives every committed raw
//! record and every generation invalidation in deterministic order. Any missing
//! or mismatched acknowledgement permanently poisons the hub.

use std::{future::Future, pin::Pin, time::Duration};

use eew_capture::CaptureReceipt;
use eew_domain::ContentHash;
use serde::Serialize;
use thiserror::Error;

use crate::ClockReading;

pub const ACQUISITION_CONTINUITY_COMMIT_SCHEMA: &str = "eew.acquisition-continuity.commit/1";
pub const ACQUISITION_CONTINUITY_INVALIDATION_SCHEMA: &str =
    "eew.acquisition-continuity.invalidation/1";
pub const ACQUISITION_CONTINUITY_FINALIZATION_SCHEMA: &str =
    "eew.acquisition-continuity.finalization/1";
pub const ACQUISITION_CONTINUITY_ACKNOWLEDGEMENT_SCHEMA: &str =
    "eew.acquisition-continuity.acknowledgement/1";
pub const ACQUISITION_CONTINUITY_HUB_SUMMARY_SCHEMA_V1: &str =
    "eew.acquisition-continuity.hub-summary/1";
pub const ACQUISITION_CONTINUITY_HUB_SUMMARY_SCHEMA: &str =
    "eew.acquisition-continuity.hub-summary/2";
pub const MAX_ACQUISITION_CONTINUITY_CONSUMERS: usize = 8;
pub const MIN_ACQUISITION_CONTINUITY_ACKNOWLEDGEMENT_TIMEOUT_MILLIS: u64 = 1;
pub const MAX_ACQUISITION_CONTINUITY_ACKNOWLEDGEMENT_TIMEOUT_MILLIS: u64 = 300_000;

pub type AcquisitionContinuityFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Stable downstream ownership slots. Only StationXML is activated by Package
/// C; the remaining variants reserve the same mandatory barrier contract for
/// later bounded consumers.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AcquisitionContinuityConsumerKind {
    StationXml,
    Waveform,
    Station,
    Detector,
    Event,
    GroundMotion,
    Policy,
    Alert,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AcquisitionContinuityInvalidationCause {
    BranchLoss,
    StorageIntegrityLoss,
    DuplicateConflict,
    SequenceDiscontinuity,
    SequenceReset,
    LegacySequenceWrap,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct AcquisitionContinuityCommit {
    pub schema_version: &'static str,
    pub continuity_generation: u64,
    pub capture: CaptureReceipt,
    pub exposure_event_ordinal: u64,
    pub resume_event_ordinal: u64,
    pub effective_time: ClockReading,
}

impl AcquisitionContinuityCommit {
    pub fn new(
        continuity_generation: u64,
        capture: CaptureReceipt,
        exposure_event_ordinal: u64,
        resume_event_ordinal: u64,
        effective_time: ClockReading,
    ) -> Result<Self, AcquisitionContinuityError> {
        if exposure_event_ordinal == 0 || resume_event_ordinal == 0 {
            return Err(AcquisitionContinuityError::InvalidEventOrdinal);
        }
        Ok(Self {
            schema_version: ACQUISITION_CONTINUITY_COMMIT_SCHEMA,
            continuity_generation,
            capture,
            exposure_event_ordinal,
            resume_event_ordinal,
            effective_time,
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct AcquisitionContinuityInvalidation {
    pub schema_version: &'static str,
    pub cause: AcquisitionContinuityInvalidationCause,
    pub triggering_exposure_event_ordinal: u64,
    pub continuity_event_ordinal: u64,
    pub previous_generation: u64,
    pub next_generation: u64,
    pub last_durable_record_id: Option<String>,
    pub last_durable_resume_cursor: Option<u64>,
    pub effective_time: ClockReading,
}

impl AcquisitionContinuityInvalidation {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        cause: AcquisitionContinuityInvalidationCause,
        triggering_exposure_event_ordinal: u64,
        continuity_event_ordinal: u64,
        previous_generation: u64,
        next_generation: u64,
        last_durable_record_id: Option<String>,
        last_durable_resume_cursor: Option<u64>,
        effective_time: ClockReading,
    ) -> Result<Self, AcquisitionContinuityError> {
        if triggering_exposure_event_ordinal == 0 || continuity_event_ordinal == 0 {
            return Err(AcquisitionContinuityError::InvalidEventOrdinal);
        }
        let expected = previous_generation
            .checked_add(1)
            .ok_or(AcquisitionContinuityError::GenerationOverflow)?;
        if next_generation != expected {
            return Err(AcquisitionContinuityError::InvalidGenerationTransition {
                previous: previous_generation,
                next: next_generation,
            });
        }
        if last_durable_record_id
            .as_deref()
            .is_some_and(|record_id| ContentHash::from_hex(record_id).is_err())
        {
            return Err(AcquisitionContinuityError::InvalidLastDurableRecordId);
        }
        Ok(Self {
            schema_version: ACQUISITION_CONTINUITY_INVALIDATION_SCHEMA,
            cause,
            triggering_exposure_event_ordinal,
            continuity_event_ordinal,
            previous_generation,
            next_generation,
            last_durable_record_id,
            last_durable_resume_cursor,
            effective_time,
        })
    }
}

/// Final downstream drain boundary after capture/raw/ledger final verification.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct AcquisitionContinuityFinalization {
    pub schema_version: &'static str,
    pub continuity_generation: u64,
    pub committed_records_acknowledged: u64,
    pub invalidations_acknowledged: u64,
    pub effective_time: ClockReading,
}

impl AcquisitionContinuityFinalization {
    pub fn new(
        continuity_generation: u64,
        committed_records_acknowledged: u64,
        invalidations_acknowledged: u64,
        effective_time: ClockReading,
    ) -> Result<Self, AcquisitionContinuityError> {
        if continuity_generation != invalidations_acknowledged {
            return Err(AcquisitionContinuityError::FinalizationMismatch);
        }
        Ok(Self {
            schema_version: ACQUISITION_CONTINUITY_FINALIZATION_SCHEMA,
            continuity_generation,
            committed_records_acknowledged,
            invalidations_acknowledged,
            effective_time,
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "command", rename_all = "snake_case")]
pub enum AcquisitionContinuityCommand {
    Commit(AcquisitionContinuityCommit),
    Invalidate(AcquisitionContinuityInvalidation),
    Finalize(AcquisitionContinuityFinalization),
}

impl AcquisitionContinuityCommand {
    #[must_use]
    pub const fn resulting_generation(&self) -> u64 {
        match self {
            Self::Commit(commit) => commit.continuity_generation,
            Self::Invalidate(invalidation) => invalidation.next_generation,
            Self::Finalize(finalization) => finalization.continuity_generation,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AcquisitionContinuityAcknowledgementOutcome {
    Applied,
    DownstreamUnavailable,
}

/// Exact echo acknowledgement. Echoing the complete value-free command makes
/// it impossible to acknowledge a different generation or record by accident.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct AcquisitionContinuityAcknowledgement {
    pub schema_version: &'static str,
    pub consumer: AcquisitionContinuityConsumerKind,
    pub command: AcquisitionContinuityCommand,
    pub outcome: AcquisitionContinuityAcknowledgementOutcome,
}

impl AcquisitionContinuityAcknowledgement {
    #[must_use]
    pub const fn new(
        consumer: AcquisitionContinuityConsumerKind,
        command: AcquisitionContinuityCommand,
        outcome: AcquisitionContinuityAcknowledgementOutcome,
    ) -> Self {
        Self {
            schema_version: ACQUISITION_CONTINUITY_ACKNOWLEDGEMENT_SCHEMA,
            consumer,
            command,
            outcome,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Error, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AcquisitionContinuityConsumerFailure {
    #[error("consumer command queue is closed")]
    QueueClosed,
    #[error("consumer acknowledgement channel is closed")]
    AcknowledgementClosed,
    #[error("consumer worker failed")]
    WorkerFailed,
    #[error("consumer rejected the continuity generation")]
    InvalidGeneration,
    #[error("consumer state is unavailable")]
    InternalState,
}

pub trait AcquisitionContinuityConsumer: Send {
    fn kind(&self) -> AcquisitionContinuityConsumerKind;

    fn apply<'a>(
        &'a mut self,
        command: AcquisitionContinuityCommand,
    ) -> AcquisitionContinuityFuture<
        'a,
        Result<AcquisitionContinuityAcknowledgement, AcquisitionContinuityConsumerFailure>,
    >;
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct AcquisitionContinuityHubSummary {
    pub schema_version: &'static str,
    pub registered_consumers: Vec<AcquisitionContinuityConsumerKind>,
    pub acknowledgement_timeout_millis: u64,
    pub current_generation: u64,
    pub committed_records_acknowledged: u64,
    pub invalidations_acknowledged: u64,
    pub finalization_acknowledged_consumers: u64,
    pub finalized: bool,
    pub poisoned: bool,
    pub provider_contacted: bool,
    pub scientific_processing: bool,
    pub warning_capability: bool,
}

pub struct AcquisitionContinuityHub {
    consumers: Vec<Box<dyn AcquisitionContinuityConsumer>>,
    acknowledgement_timeout: Duration,
    acknowledgement_timeout_millis: u64,
    current_generation: u64,
    committed_records_acknowledged: u64,
    invalidations_acknowledged: u64,
    finalization_acknowledged_consumers: u64,
    finalized: bool,
    poisoned: bool,
}

impl AcquisitionContinuityHub {
    pub fn new(
        mut consumers: Vec<Box<dyn AcquisitionContinuityConsumer>>,
        acknowledgement_timeout: Duration,
    ) -> Result<Self, AcquisitionContinuityError> {
        if consumers.is_empty() {
            return Err(AcquisitionContinuityError::NoConsumers);
        }
        if consumers.len() > MAX_ACQUISITION_CONTINUITY_CONSUMERS {
            return Err(AcquisitionContinuityError::TooManyConsumers {
                observed: consumers.len(),
                maximum: MAX_ACQUISITION_CONTINUITY_CONSUMERS,
            });
        }
        let acknowledgement_timeout_millis = u64::try_from(acknowledgement_timeout.as_millis())
            .map_err(
                |_| AcquisitionContinuityError::InvalidAcknowledgementTimeout {
                    observed_millis: u64::MAX,
                    minimum_millis: MIN_ACQUISITION_CONTINUITY_ACKNOWLEDGEMENT_TIMEOUT_MILLIS,
                    maximum_millis: MAX_ACQUISITION_CONTINUITY_ACKNOWLEDGEMENT_TIMEOUT_MILLIS,
                },
            )?;
        if !(MIN_ACQUISITION_CONTINUITY_ACKNOWLEDGEMENT_TIMEOUT_MILLIS
            ..=MAX_ACQUISITION_CONTINUITY_ACKNOWLEDGEMENT_TIMEOUT_MILLIS)
            .contains(&acknowledgement_timeout_millis)
        {
            return Err(AcquisitionContinuityError::InvalidAcknowledgementTimeout {
                observed_millis: acknowledgement_timeout_millis,
                minimum_millis: MIN_ACQUISITION_CONTINUITY_ACKNOWLEDGEMENT_TIMEOUT_MILLIS,
                maximum_millis: MAX_ACQUISITION_CONTINUITY_ACKNOWLEDGEMENT_TIMEOUT_MILLIS,
            });
        }
        consumers.sort_by_key(|consumer| consumer.kind());
        for pair in consumers.windows(2) {
            if pair[0].kind() == pair[1].kind() {
                return Err(AcquisitionContinuityError::DuplicateConsumer {
                    consumer: pair[0].kind(),
                });
            }
        }
        Ok(Self {
            consumers,
            acknowledgement_timeout,
            acknowledgement_timeout_millis,
            current_generation: 0,
            committed_records_acknowledged: 0,
            invalidations_acknowledged: 0,
            finalization_acknowledged_consumers: 0,
            finalized: false,
            poisoned: false,
        })
    }

    pub async fn dispatch_commit(
        &mut self,
        commit: AcquisitionContinuityCommit,
    ) -> Result<Vec<AcquisitionContinuityAcknowledgement>, AcquisitionContinuityError> {
        self.require_open()?;
        if commit.continuity_generation != self.current_generation {
            self.poisoned = true;
            return Err(AcquisitionContinuityError::CommitGenerationMismatch {
                expected: self.current_generation,
                observed: commit.continuity_generation,
            });
        }
        let next_commit_count = self
            .committed_records_acknowledged
            .checked_add(1)
            .ok_or(AcquisitionContinuityError::AccountingOverflow)?;
        let acknowledgements = self
            .dispatch(AcquisitionContinuityCommand::Commit(commit))
            .await?;
        self.committed_records_acknowledged = next_commit_count;
        Ok(acknowledgements)
    }

    pub async fn invalidate(
        &mut self,
        invalidation: AcquisitionContinuityInvalidation,
    ) -> Result<Vec<AcquisitionContinuityAcknowledgement>, AcquisitionContinuityError> {
        self.require_open()?;
        if invalidation.previous_generation != self.current_generation {
            self.poisoned = true;
            return Err(AcquisitionContinuityError::InvalidationGenerationMismatch {
                expected: self.current_generation,
                observed: invalidation.previous_generation,
            });
        }
        let next_generation = invalidation.next_generation;
        let next_invalidation_count = self
            .invalidations_acknowledged
            .checked_add(1)
            .ok_or(AcquisitionContinuityError::AccountingOverflow)?;
        let acknowledgements = self
            .dispatch(AcquisitionContinuityCommand::Invalidate(invalidation))
            .await?;
        self.current_generation = next_generation;
        self.invalidations_acknowledged = next_invalidation_count;
        Ok(acknowledgements)
    }

    pub async fn finalize(
        &mut self,
        finalization: AcquisitionContinuityFinalization,
    ) -> Result<Vec<AcquisitionContinuityAcknowledgement>, AcquisitionContinuityError> {
        self.require_open()?;
        if finalization.continuity_generation != self.current_generation
            || finalization.committed_records_acknowledged != self.committed_records_acknowledged
            || finalization.invalidations_acknowledged != self.invalidations_acknowledged
        {
            self.poisoned = true;
            return Err(AcquisitionContinuityError::FinalizationMismatch);
        }
        let acknowledgements = self
            .dispatch(AcquisitionContinuityCommand::Finalize(finalization))
            .await?;
        self.finalization_acknowledged_consumers =
            u64::try_from(acknowledgements.len()).map_err(|_| {
                self.poisoned = true;
                AcquisitionContinuityError::AccountingOverflow
            })?;
        self.finalized = true;
        Ok(acknowledgements)
    }

    fn require_open(&mut self) -> Result<(), AcquisitionContinuityError> {
        if self.finalized {
            self.poisoned = true;
            Err(AcquisitionContinuityError::AlreadyFinalized)
        } else {
            Ok(())
        }
    }

    async fn dispatch(
        &mut self,
        command: AcquisitionContinuityCommand,
    ) -> Result<Vec<AcquisitionContinuityAcknowledgement>, AcquisitionContinuityError> {
        if self.poisoned {
            return Err(AcquisitionContinuityError::Poisoned);
        }
        let mut acknowledgements = Vec::with_capacity(self.consumers.len());
        for consumer in &mut self.consumers {
            let kind = consumer.kind();
            let acknowledgement = match tokio::time::timeout(
                self.acknowledgement_timeout,
                consumer.apply(command.clone()),
            )
            .await
            {
                Ok(Ok(acknowledgement)) => acknowledgement,
                Ok(Err(source)) => {
                    self.poisoned = true;
                    return Err(AcquisitionContinuityError::ConsumerFailure {
                        consumer: kind,
                        source,
                    });
                }
                Err(_) => {
                    self.poisoned = true;
                    return Err(AcquisitionContinuityError::ConsumerTimeout {
                        consumer: kind,
                        timeout_millis: self.acknowledgement_timeout_millis,
                    });
                }
            };
            if acknowledgement.schema_version != ACQUISITION_CONTINUITY_ACKNOWLEDGEMENT_SCHEMA
                || acknowledgement.consumer != kind
                || acknowledgement.command != command
            {
                self.poisoned = true;
                return Err(AcquisitionContinuityError::AcknowledgementMismatch { consumer: kind });
            }
            if matches!(
                command,
                AcquisitionContinuityCommand::Invalidate(_)
                    | AcquisitionContinuityCommand::Finalize(_)
            ) && acknowledgement.outcome != AcquisitionContinuityAcknowledgementOutcome::Applied
            {
                self.poisoned = true;
                return Err(AcquisitionContinuityError::InvalidationUnavailable { consumer: kind });
            }
            acknowledgements.push(acknowledgement);
        }
        Ok(acknowledgements)
    }

    #[must_use]
    pub fn summary(&self) -> AcquisitionContinuityHubSummary {
        AcquisitionContinuityHubSummary {
            schema_version: ACQUISITION_CONTINUITY_HUB_SUMMARY_SCHEMA,
            registered_consumers: self
                .consumers
                .iter()
                .map(|consumer| consumer.kind())
                .collect(),
            acknowledgement_timeout_millis: self.acknowledgement_timeout_millis,
            current_generation: self.current_generation,
            committed_records_acknowledged: self.committed_records_acknowledged,
            invalidations_acknowledged: self.invalidations_acknowledged,
            finalization_acknowledged_consumers: self.finalization_acknowledged_consumers,
            finalized: self.finalized,
            poisoned: self.poisoned,
            provider_contacted: false,
            scientific_processing: false,
            warning_capability: false,
        }
    }

    #[must_use]
    pub const fn acknowledgement_timeout_millis(&self) -> u64 {
        self.acknowledgement_timeout_millis
    }
}

#[derive(Debug, Error)]
pub enum AcquisitionContinuityError {
    #[error("at least one acquisition-continuity consumer is required")]
    NoConsumers,
    #[error("acquisition-continuity consumer count {observed} exceeds {maximum}")]
    TooManyConsumers { observed: usize, maximum: usize },
    #[error(
        "acquisition-continuity acknowledgement timeout {observed_millis} ms is outside {minimum_millis}..={maximum_millis} ms"
    )]
    InvalidAcknowledgementTimeout {
        observed_millis: u64,
        minimum_millis: u64,
        maximum_millis: u64,
    },
    #[error("acquisition-continuity consumer {consumer:?} is duplicated")]
    DuplicateConsumer {
        consumer: AcquisitionContinuityConsumerKind,
    },
    #[error("acquisition-continuity event ordinals must be nonzero")]
    InvalidEventOrdinal,
    #[error("acquisition-continuity generation overflowed")]
    GenerationOverflow,
    #[error("acquisition-continuity generation transition {previous} -> {next} is invalid")]
    InvalidGenerationTransition { previous: u64, next: u64 },
    #[error("acquisition-continuity last durable record identity is not canonical SHA-256")]
    InvalidLastDurableRecordId,
    #[error("acquisition-continuity finalization disagrees with acknowledged state")]
    FinalizationMismatch,
    #[error("acquisition-continuity hub is already finalized")]
    AlreadyFinalized,
    #[error("acquisition-continuity hub is poisoned")]
    Poisoned,
    #[error("commit generation {observed} disagrees with current generation {expected}")]
    CommitGenerationMismatch { expected: u64, observed: u64 },
    #[error(
        "invalidation previous generation {observed} disagrees with current generation {expected}"
    )]
    InvalidationGenerationMismatch { expected: u64, observed: u64 },
    #[error("acquisition-continuity consumer {consumer:?} failed: {source}")]
    ConsumerFailure {
        consumer: AcquisitionContinuityConsumerKind,
        #[source]
        source: AcquisitionContinuityConsumerFailure,
    },
    #[error(
        "acquisition-continuity consumer {consumer:?} did not acknowledge within {timeout_millis} ms"
    )]
    ConsumerTimeout {
        consumer: AcquisitionContinuityConsumerKind,
        timeout_millis: u64,
    },
    #[error("acquisition-continuity consumer {consumer:?} returned a mismatched acknowledgement")]
    AcknowledgementMismatch {
        consumer: AcquisitionContinuityConsumerKind,
    },
    #[error("acquisition-continuity consumer {consumer:?} did not apply an invalidation")]
    InvalidationUnavailable {
        consumer: AcquisitionContinuityConsumerKind,
    },
    #[error("acquisition-continuity accounting overflowed")]
    AccountingOverflow,
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{Arc, Mutex},
        time::Duration,
    };

    use eew_capture::CaptureReceipt;
    use eew_domain::{MonotonicTimestamp, ServerReceiptTimestamp, UtcTimestamp};

    use super::*;

    struct RecordingConsumer {
        kind: AcquisitionContinuityConsumerKind,
        commands: Arc<Mutex<Vec<AcquisitionContinuityCommand>>>,
        failure: Option<AcquisitionContinuityConsumerFailure>,
        mismatch: bool,
    }

    struct PendingConsumer;

    impl AcquisitionContinuityConsumer for PendingConsumer {
        fn kind(&self) -> AcquisitionContinuityConsumerKind {
            AcquisitionContinuityConsumerKind::StationXml
        }

        fn apply<'a>(
            &'a mut self,
            _command: AcquisitionContinuityCommand,
        ) -> AcquisitionContinuityFuture<
            'a,
            Result<AcquisitionContinuityAcknowledgement, AcquisitionContinuityConsumerFailure>,
        > {
            Box::pin(std::future::pending())
        }
    }

    impl AcquisitionContinuityConsumer for RecordingConsumer {
        fn kind(&self) -> AcquisitionContinuityConsumerKind {
            self.kind
        }

        fn apply<'a>(
            &'a mut self,
            command: AcquisitionContinuityCommand,
        ) -> AcquisitionContinuityFuture<
            'a,
            Result<AcquisitionContinuityAcknowledgement, AcquisitionContinuityConsumerFailure>,
        > {
            Box::pin(async move {
                self.commands
                    .lock()
                    .expect("trace lock")
                    .push(command.clone());
                if let Some(failure) = self.failure {
                    return Err(failure);
                }
                let acknowledged = if self.mismatch {
                    AcquisitionContinuityCommand::Invalidate(invalidation(0, 1))
                } else {
                    command
                };
                Ok(AcquisitionContinuityAcknowledgement::new(
                    self.kind,
                    acknowledged,
                    AcquisitionContinuityAcknowledgementOutcome::Applied,
                ))
            })
        }
    }

    fn time() -> ClockReading {
        ClockReading {
            utc: ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1).expect("UTC")),
            monotonic: MonotonicTimestamp::from_nanos(2),
        }
    }

    fn invalidation(previous: u64, next: u64) -> AcquisitionContinuityInvalidation {
        AcquisitionContinuityInvalidation::new(
            AcquisitionContinuityInvalidationCause::SequenceDiscontinuity,
            1,
            2,
            previous,
            next,
            Some("11".repeat(32)),
            Some(7),
            time(),
        )
        .expect("valid invalidation")
    }

    fn capture() -> CaptureReceipt {
        CaptureReceipt {
            result_schema_version: "eew.capture.result/1",
            evidence_class: "synthetic_fault_injection",
            record_id: "record-1".to_owned(),
            chunk_id: "11".repeat(32),
            payload_sha256: "22".repeat(32),
            manifest_sha256: "33".repeat(32),
            chunk_file: "record-1.eewc".to_owned(),
            manifest_file: "record-1.eewm.json".to_owned(),
            payload_size_bytes: 1,
        }
    }

    fn consumer(
        kind: AcquisitionContinuityConsumerKind,
        commands: Arc<Mutex<Vec<AcquisitionContinuityCommand>>>,
    ) -> Box<dyn AcquisitionContinuityConsumer> {
        Box::new(RecordingConsumer {
            kind,
            commands,
            failure: None,
            mismatch: false,
        })
    }

    #[test]
    fn registration_is_nonempty_bounded_unique_and_sorted() {
        assert!(matches!(
            AcquisitionContinuityHub::new(Vec::new(), Duration::from_secs(1)),
            Err(AcquisitionContinuityError::NoConsumers)
        ));
        assert!(matches!(
            AcquisitionContinuityHub::new(
                vec![Box::new(PendingConsumer)],
                Duration::from_millis(0)
            ),
            Err(AcquisitionContinuityError::InvalidAcknowledgementTimeout { .. })
        ));
        assert!(matches!(
            AcquisitionContinuityInvalidation::new(
                AcquisitionContinuityInvalidationCause::BranchLoss,
                1,
                2,
                0,
                1,
                Some("not-a-content-hash".to_owned()),
                None,
                time(),
            ),
            Err(AcquisitionContinuityError::InvalidLastDurableRecordId)
        ));
        let trace = Arc::new(Mutex::new(Vec::new()));
        assert!(matches!(
            AcquisitionContinuityHub::new(
                vec![
                    consumer(
                        AcquisitionContinuityConsumerKind::StationXml,
                        Arc::clone(&trace)
                    ),
                    consumer(
                        AcquisitionContinuityConsumerKind::StationXml,
                        Arc::clone(&trace)
                    ),
                ],
                Duration::from_secs(1),
            ),
            Err(AcquisitionContinuityError::DuplicateConsumer { .. })
        ));
        let hub = AcquisitionContinuityHub::new(
            vec![
                consumer(AcquisitionContinuityConsumerKind::Alert, Arc::clone(&trace)),
                consumer(AcquisitionContinuityConsumerKind::StationXml, trace),
            ],
            Duration::from_secs(1),
        )
        .expect("bounded hub");
        assert_eq!(
            hub.summary().registered_consumers,
            vec![
                AcquisitionContinuityConsumerKind::StationXml,
                AcquisitionContinuityConsumerKind::Alert,
            ]
        );
    }

    #[tokio::test]
    async fn every_consumer_acknowledges_barrier_before_new_generation_commit() {
        let trace = Arc::new(Mutex::new(Vec::new()));
        let mut hub = AcquisitionContinuityHub::new(
            vec![
                consumer(
                    AcquisitionContinuityConsumerKind::StationXml,
                    Arc::clone(&trace),
                ),
                consumer(
                    AcquisitionContinuityConsumerKind::Waveform,
                    Arc::clone(&trace),
                ),
            ],
            Duration::from_secs(1),
        )
        .expect("hub");
        hub.invalidate(invalidation(0, 1)).await.expect("barrier");
        hub.dispatch_commit(
            AcquisitionContinuityCommit::new(1, capture(), 3, 4, time()).expect("commit"),
        )
        .await
        .expect("commit acknowledgement");
        let commands = trace.lock().expect("trace lock");
        assert_eq!(commands.len(), 4);
        assert!(matches!(
            commands[0],
            AcquisitionContinuityCommand::Invalidate(_)
        ));
        assert!(matches!(
            commands[1],
            AcquisitionContinuityCommand::Invalidate(_)
        ));
        assert!(matches!(
            commands[2],
            AcquisitionContinuityCommand::Commit(_)
        ));
        assert!(matches!(
            commands[3],
            AcquisitionContinuityCommand::Commit(_)
        ));
        let summary = hub.summary();
        assert_eq!(summary.current_generation, 1);
        assert_eq!(summary.invalidations_acknowledged, 1);
        assert_eq!(summary.committed_records_acknowledged, 1);
        assert!(!summary.poisoned);
    }

    #[tokio::test]
    async fn finalization_is_exact_drained_once_and_closes_the_hub() {
        let trace = Arc::new(Mutex::new(Vec::new()));
        let mut hub = AcquisitionContinuityHub::new(
            vec![
                consumer(
                    AcquisitionContinuityConsumerKind::StationXml,
                    Arc::clone(&trace),
                ),
                consumer(AcquisitionContinuityConsumerKind::Waveform, trace),
            ],
            Duration::from_secs(1),
        )
        .expect("hub");
        hub.dispatch_commit(
            AcquisitionContinuityCommit::new(0, capture(), 1, 2, time()).expect("commit"),
        )
        .await
        .expect("commit acknowledgement");
        let finalization =
            AcquisitionContinuityFinalization::new(0, 1, 0, time()).expect("finalization");
        let acknowledgements = hub.finalize(finalization.clone()).await.expect("finalize");
        assert_eq!(acknowledgements.len(), 2);
        assert!(acknowledgements.iter().all(|acknowledgement| {
            acknowledgement.command == AcquisitionContinuityCommand::Finalize(finalization.clone())
                && acknowledgement.outcome == AcquisitionContinuityAcknowledgementOutcome::Applied
        }));
        let summary = hub.summary();
        assert!(summary.finalized);
        assert_eq!(summary.finalization_acknowledged_consumers, 2);
        assert!(!summary.poisoned);
        assert!(matches!(
            hub.dispatch_commit(
                AcquisitionContinuityCommit::new(0, capture(), 3, 4, time()).expect("commit")
            )
            .await,
            Err(AcquisitionContinuityError::AlreadyFinalized)
        ));
        assert!(hub.summary().poisoned);
    }

    #[tokio::test]
    async fn consumer_failure_or_mismatched_acknowledgement_poison_the_hub() {
        let trace = Arc::new(Mutex::new(Vec::new()));
        let mut failing = AcquisitionContinuityHub::new(
            vec![Box::new(RecordingConsumer {
                kind: AcquisitionContinuityConsumerKind::StationXml,
                commands: Arc::clone(&trace),
                failure: Some(AcquisitionContinuityConsumerFailure::AcknowledgementClosed),
                mismatch: false,
            })],
            Duration::from_secs(1),
        )
        .expect("hub");
        assert!(matches!(
            failing.invalidate(invalidation(0, 1)).await,
            Err(AcquisitionContinuityError::ConsumerFailure { .. })
        ));
        assert!(failing.summary().poisoned);
        assert!(matches!(
            failing.invalidate(invalidation(0, 1)).await,
            Err(AcquisitionContinuityError::Poisoned)
        ));

        let mut mismatched = AcquisitionContinuityHub::new(
            vec![Box::new(RecordingConsumer {
                kind: AcquisitionContinuityConsumerKind::StationXml,
                commands: trace,
                failure: None,
                mismatch: true,
            })],
            Duration::from_secs(1),
        )
        .expect("hub");
        let commit = AcquisitionContinuityCommit::new(0, capture(), 3, 4, time()).expect("commit");
        assert!(matches!(
            mismatched.dispatch_commit(commit).await,
            Err(AcquisitionContinuityError::AcknowledgementMismatch { .. })
        ));
        assert!(mismatched.summary().poisoned);
    }

    #[tokio::test]
    async fn acknowledgement_timeout_is_typed_and_poisoning() {
        let mut hub = AcquisitionContinuityHub::new(
            vec![Box::new(PendingConsumer)],
            Duration::from_millis(1),
        )
        .expect("bounded timeout hub");
        let commit = AcquisitionContinuityCommit::new(0, capture(), 3, 4, time()).expect("commit");
        assert!(matches!(
            hub.dispatch_commit(commit).await,
            Err(AcquisitionContinuityError::ConsumerTimeout {
                consumer: AcquisitionContinuityConsumerKind::StationXml,
                timeout_millis: 1,
            })
        ));
        assert!(hub.summary().poisoned);
    }
}
