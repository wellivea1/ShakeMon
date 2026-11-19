use std::sync::Arc;

use eew_capture::{
    CaptureError, CaptureFormatV1StorageBudget, CaptureStorageMonitor, CaptureStorageSnapshot,
};
use serde::Serialize;
use thiserror::Error;

use crate::{ValidatedCaptureRunPolicy, pipeline::StorageObservationError};

/// Capacity state derived from one exact storage observation.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureCapacityState {
    /// Available bytes remain at or above the warning threshold.
    Healthy,
    /// Available bytes are below warning but strictly above stop.
    Degraded,
    /// Available bytes are at or below stop; no new chunk is allowed.
    Stop,
}

/// Stable reason that capture intake must end before another write.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureRunStopReason {
    /// Caller-available bytes crossed the registered stop threshold.
    CapacityThreshold,
    /// The capacity/inventory probe failed, so continuation is not authorized.
    CapacityProbeFailure,
    /// A temporary object remained outside an active serial write.
    TemporaryObjectObserved,
    /// Finalized bytes reached the registered run ceiling.
    FinalizedByteLimit,
    /// Finalized plus temporary file count reached the registered ceiling.
    FileCountLimit,
    /// Original transport bytes reached the registered run ceiling.
    OriginalPayloadByteLimit,
    /// A known staged frame did not start its write after its connection stopped.
    CaptureIntakeStopped,
    /// The flat format-1 inventory did not match the durable record count.
    StorageInventoryMismatch,
}

/// Non-sensitive exact values from one capacity/inventory check.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct CaptureStorageObservation {
    pub available_bytes: u64,
    pub finalized_bytes: u64,
    pub temporary_bytes: u64,
    pub finalized_file_count: u64,
    pub temporary_file_count: u64,
    pub capacity_state: CaptureCapacityState,
}

impl CaptureStorageObservation {
    fn from_snapshot(snapshot: CaptureStorageSnapshot, policy: ValidatedCaptureRunPolicy) -> Self {
        let capacity_state = if snapshot.available_bytes() <= policy.stop_free_bytes() {
            CaptureCapacityState::Stop
        } else if snapshot.available_bytes() < policy.warning_free_bytes() {
            CaptureCapacityState::Degraded
        } else {
            CaptureCapacityState::Healthy
        };
        Self {
            available_bytes: snapshot.available_bytes(),
            finalized_bytes: snapshot.finalized_bytes(),
            temporary_bytes: snapshot.temporary_bytes(),
            finalized_file_count: snapshot.finalized_file_count(),
            temporary_file_count: snapshot.temporary_file_count(),
            capacity_state,
        }
    }

    fn total_file_count(self) -> u64 {
        self.finalized_file_count
            .saturating_add(self.temporary_file_count)
    }
}

/// Successful no-contact run-safety preflight.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct CaptureRunPreflight {
    pub schema_version: &'static str,
    pub storage: CaptureStorageObservation,
    pub required_start_available_bytes: u64,
    pub capture_root_empty: bool,
    pub provider_contacted: bool,
}

/// Fail-closed preflight and checked-arithmetic errors.
#[derive(Debug, Error)]
pub enum CaptureRunSafetyError {
    /// Capacity or inventory could not be observed.
    #[error("capture storage preflight failed: {0}")]
    Storage(#[from] CaptureError),
    /// A fresh run found prior, temporary, or unrelated objects.
    #[error(
        "capture root must be empty before a new run; found {finalized_files} finalized and {temporary_files} temporary file(s)"
    )]
    NonEmptyCaptureRoot {
        finalized_files: u64,
        temporary_files: u64,
    },
    /// Available space cannot cover all authorized output plus staging and reserve.
    #[error(
        "capture storage has {available_bytes} available bytes; startup requires at least {required_bytes}"
    )]
    InsufficientStartCapacity {
        available_bytes: u64,
        required_bytes: u64,
    },
    /// Startup observation already crossed the registered stop threshold.
    #[error(
        "capture storage has {available_bytes} available bytes, at or below the {stop_free_bytes}-byte stop threshold"
    )]
    StopThresholdAtStartup {
        available_bytes: u64,
        stop_free_bytes: u64,
    },
}

/// Validates an empty root and the complete authorized-space inequality before
/// provider contact. This function reads metadata only and never mutates storage.
pub fn preflight_capture_run(
    policy: ValidatedCaptureRunPolicy,
    monitor: &dyn CaptureStorageMonitor,
) -> Result<CaptureRunPreflight, CaptureRunSafetyError> {
    preflight_from_snapshot(policy, monitor.snapshot()?)
}

fn preflight_from_snapshot(
    policy: ValidatedCaptureRunPolicy,
    snapshot: CaptureStorageSnapshot,
) -> Result<CaptureRunPreflight, CaptureRunSafetyError> {
    let storage = CaptureStorageObservation::from_snapshot(snapshot, policy);
    if storage.finalized_bytes != 0
        || storage.temporary_bytes != 0
        || storage.finalized_file_count != 0
        || storage.temporary_file_count != 0
    {
        return Err(CaptureRunSafetyError::NonEmptyCaptureRoot {
            finalized_files: storage.finalized_file_count,
            temporary_files: storage.temporary_file_count,
        });
    }
    if storage.available_bytes < policy.required_start_available_bytes() {
        return Err(CaptureRunSafetyError::InsufficientStartCapacity {
            available_bytes: storage.available_bytes,
            required_bytes: policy.required_start_available_bytes(),
        });
    }
    if storage.capacity_state == CaptureCapacityState::Stop {
        return Err(CaptureRunSafetyError::StopThresholdAtStartup {
            available_bytes: storage.available_bytes,
            stop_free_bytes: policy.stop_free_bytes(),
        });
    }
    Ok(CaptureRunPreflight {
        schema_version: "eew.capture-run.preflight/1",
        storage,
        required_start_available_bytes: policy.required_start_available_bytes(),
        capture_root_empty: true,
        provider_contacted: false,
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CaptureStorageCheck {
    pub observation: CaptureStorageObservation,
    pub state_changed: bool,
    pub stop_reason: Option<CaptureRunStopReason>,
}

enum StorageObserver {
    Queued {
        client: crate::PipelineClient,
        monitor: Arc<dyn CaptureStorageMonitor>,
        maximum_wait: std::time::Duration,
    },
    // Deterministic capacity/virtual-time fixtures supply their own snapshots.
    #[cfg(test)]
    Direct(Arc<dyn CaptureStorageMonitor>),
}

impl StorageObserver {
    async fn snapshot(
        &self,
        deadline: tokio::time::Instant,
    ) -> Result<CaptureStorageSnapshot, StorageObservationError> {
        match self {
            Self::Queued {
                client,
                monitor,
                maximum_wait,
            } => {
                let observation_deadline = tokio::time::Instant::now() + *maximum_wait;
                let result = client
                    .snapshot_before(monitor.clone(), deadline.min(observation_deadline))
                    .await;
                // A shorter observation timeout is a probe failure. Only
                // the caller knows what its own expired deadline means.
                match result {
                    Err(error @ StorageObservationError::Deadline)
                        if observation_deadline < deadline =>
                    {
                        Err(error.into_capture_error().into())
                    }
                    result => result,
                }
            }
            #[cfg(test)]
            Self::Direct(monitor) => monitor.snapshot().map_err(Into::into),
        }
    }
}

pub(crate) struct CaptureRunGuard {
    policy: ValidatedCaptureRunPolicy,
    observer: StorageObserver,
    last_capacity_state: CaptureCapacityState,
    minimum_available_bytes: u64,
    warning_observed: bool,
    capacity_checks: u64,
}

impl CaptureRunGuard {
    pub(crate) async fn start_queued(
        policy: ValidatedCaptureRunPolicy,
        monitor: Arc<dyn CaptureStorageMonitor>,
        client: &crate::PipelineClient,
        maximum_wait: std::time::Duration,
    ) -> Result<(Self, CaptureRunPreflight), CaptureRunSafetyError> {
        let observer = StorageObserver::Queued {
            client: client.clone(),
            monitor,
            maximum_wait,
        };
        let deadline = tokio::time::Instant::now() + policy.max_duration();
        let snapshot = observer
            .snapshot(deadline)
            .await
            .map_err(StorageObservationError::into_capture_error)?;
        let preflight = preflight_from_snapshot(policy, snapshot)?;
        Ok((Self::new(policy, observer, preflight), preflight))
    }

    #[cfg(test)]
    pub(crate) fn start(
        policy: ValidatedCaptureRunPolicy,
        monitor: Arc<dyn CaptureStorageMonitor>,
    ) -> Result<(Self, CaptureRunPreflight), CaptureRunSafetyError> {
        let preflight = preflight_capture_run(policy, monitor.as_ref())?;
        Ok((
            Self::new(policy, StorageObserver::Direct(monitor), preflight),
            preflight,
        ))
    }

    fn new(
        policy: ValidatedCaptureRunPolicy,
        observer: StorageObserver,
        preflight: CaptureRunPreflight,
    ) -> Self {
        Self {
            policy,
            observer,
            last_capacity_state: preflight.storage.capacity_state,
            minimum_available_bytes: preflight.storage.available_bytes,
            warning_observed: preflight.storage.capacity_state != CaptureCapacityState::Healthy,
            capacity_checks: 1,
        }
    }

    pub(crate) const fn policy(&self) -> ValidatedCaptureRunPolicy {
        self.policy
    }

    pub(crate) const fn minimum_available_bytes(&self) -> u64 {
        self.minimum_available_bytes
    }

    pub(crate) const fn warning_observed(&self) -> bool {
        self.warning_observed
    }

    pub(crate) const fn capacity_checks(&self) -> u64 {
        self.capacity_checks
    }

    pub(crate) async fn check_storage(
        &mut self,
        expected_captured_records: u64,
        run_deadline: tokio::time::Instant,
    ) -> Result<CaptureStorageCheck, StorageObservationError> {
        let snapshot = self.observer.snapshot(run_deadline).await?;
        let observation = CaptureStorageObservation::from_snapshot(snapshot, self.policy);
        self.capacity_checks = self.capacity_checks.saturating_add(1);
        self.minimum_available_bytes = self
            .minimum_available_bytes
            .min(observation.available_bytes);
        if observation.capacity_state != CaptureCapacityState::Healthy {
            self.warning_observed = true;
        }
        let state_changed = observation.capacity_state != self.last_capacity_state;
        self.last_capacity_state = observation.capacity_state;
        let expected_files = expected_captured_records.saturating_mul(2);
        let stop_reason = if observation.temporary_bytes > 0 || observation.temporary_file_count > 0
        {
            Some(CaptureRunStopReason::TemporaryObjectObserved)
        } else if observation.finalized_file_count != expected_files {
            Some(CaptureRunStopReason::StorageInventoryMismatch)
        } else if observation.finalized_bytes > self.policy.max_finalized_bytes() {
            Some(CaptureRunStopReason::FinalizedByteLimit)
        } else if observation.total_file_count() > self.policy.max_file_count() {
            Some(CaptureRunStopReason::FileCountLimit)
        } else if observation.capacity_state == CaptureCapacityState::Stop {
            Some(CaptureRunStopReason::CapacityThreshold)
        } else {
            None
        };
        Ok(CaptureStorageCheck {
            observation,
            state_changed,
            stop_reason,
        })
    }

    pub(crate) async fn project_record(
        &mut self,
        captured_records: u64,
        captured_original_payload_bytes: u64,
        payload_bytes: usize,
        deadline: tokio::time::Instant,
    ) -> Result<CaptureStorageCheck, StorageObservationError> {
        let mut check = self.check_storage(captured_records, deadline).await?;
        if check.stop_reason.is_some() {
            return Ok(check);
        }
        let budget = CaptureFormatV1StorageBudget::for_payload_bytes(payload_bytes)?;
        let projected_original =
            captured_original_payload_bytes.saturating_add(budget.original_payload_bytes());
        let projected_finalized = check
            .observation
            .finalized_bytes
            .saturating_add(budget.worst_case_finalized_bytes());
        let projected_files = check
            .observation
            .finalized_file_count
            .saturating_add(budget.finalized_file_count());
        check.stop_reason = if projected_original > self.policy.max_original_payload_bytes() {
            Some(CaptureRunStopReason::OriginalPayloadByteLimit)
        } else if projected_finalized > self.policy.max_finalized_bytes() {
            Some(CaptureRunStopReason::FinalizedByteLimit)
        } else if projected_files > self.policy.max_file_count() {
            Some(CaptureRunStopReason::FileCountLimit)
        } else {
            None
        };
        Ok(check)
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::VecDeque, path::PathBuf, sync::Mutex};

    use eew_capture::{CaptureError, CaptureStorageMonitor, CaptureStorageSnapshot};

    use crate::{AppConfig, ConfigValidationContext, ValidatedConfig};

    use super::*;

    struct ScriptedMonitor {
        snapshots: Mutex<VecDeque<Result<CaptureStorageSnapshot, &'static str>>>,
    }

    impl ScriptedMonitor {
        fn new(snapshots: Vec<CaptureStorageSnapshot>) -> Self {
            Self {
                snapshots: Mutex::new(snapshots.into_iter().map(Ok).collect()),
            }
        }
    }

    impl CaptureStorageMonitor for ScriptedMonitor {
        fn snapshot(&self) -> Result<CaptureStorageSnapshot, CaptureError> {
            self.snapshots
                .lock()
                .map_err(|_| CaptureError::StorageFailure {
                    operation: "scripted_monitor",
                    message: "lock poisoned".to_owned(),
                })?
                .pop_front()
                .ok_or(CaptureError::StorageFailure {
                    operation: "scripted_monitor",
                    message: "script exhausted".to_owned(),
                })?
                .map_err(|message| CaptureError::StorageFailure {
                    operation: "scripted_monitor",
                    message: message.to_owned(),
                })
        }
    }

    fn policy() -> Result<ValidatedCaptureRunPolicy, Box<dyn std::error::Error>> {
        let raw: AppConfig = toml::from_str(
            r#"
                schema_version = 2
                [runtime]
                channel_capacity = 2
                [capture]
                max_payload_bytes = 1024
                [capture.run_safety]
                max_duration_millis = 60000
                capacity_check_interval_millis = 1000
                max_records = 10
                max_original_payload_bytes = 10240
                max_finalized_bytes = 2000000
                max_temporary_bytes = 131072
                max_file_count = 20
                max_staging_bytes = 131072
                warning_free_bytes = 4000000
                stop_free_bytes = 3000000
                reserved_operator_bytes = 1048576
                [capture.data_directory]
                kind = "platform_data"
                relative = "experimental-eew/capture"
                [provider]
                enabled = false
            "#,
        )?;
        let validated = ValidatedConfig::validate(
            raw,
            &ConfigValidationContext::new(None, PathBuf::from("C:/data")),
        )?;
        Ok(*validated.capture_run_policy().ok_or("policy missing")?)
    }

    #[test]
    fn preflight_requires_empty_root_and_full_authorized_capacity()
    -> Result<(), Box<dyn std::error::Error>> {
        let policy = policy()?;
        let insufficient = ScriptedMonitor::new(vec![CaptureStorageSnapshot::new(
            policy.required_start_available_bytes() - 1,
            0,
            0,
            0,
            0,
        )]);
        assert!(matches!(
            preflight_capture_run(policy, &insufficient),
            Err(CaptureRunSafetyError::InsufficientStartCapacity { .. })
        ));
        let non_empty = ScriptedMonitor::new(vec![CaptureStorageSnapshot::new(
            policy.required_start_available_bytes(),
            1,
            0,
            1,
            0,
        )]);
        assert!(matches!(
            preflight_capture_run(policy, &non_empty),
            Err(CaptureRunSafetyError::NonEmptyCaptureRoot { .. })
        ));
        let startup_stop = ScriptedMonitor::new(vec![CaptureStorageSnapshot::new(
            policy.required_start_available_bytes(),
            0,
            0,
            0,
            0,
        )]);
        let high_stop_policy = policy.with_test_free_thresholds(
            policy.required_start_available_bytes() + 1,
            policy.required_start_available_bytes(),
        );
        assert!(matches!(
            preflight_capture_run(high_stop_policy, &startup_stop),
            Err(CaptureRunSafetyError::StopThresholdAtStartup { .. })
        ));
        Ok(())
    }

    #[tokio::test]
    async fn a_late_storage_snapshot_cannot_authorize_an_observation_after_its_deadline()
    -> Result<(), Box<dyn std::error::Error>> {
        use eew_capture::FilesystemCaptureStorage;
        use std::{
            sync::{
                atomic::{AtomicUsize, Ordering},
                mpsc,
            },
            time::Duration,
        };
        use tokio::time::Instant;

        struct DelayedMonitor {
            calls: AtomicUsize,
            release: Mutex<mpsc::Receiver<()>>,
            available: u64,
        }
        impl CaptureStorageMonitor for DelayedMonitor {
            fn snapshot(&self) -> Result<CaptureStorageSnapshot, CaptureError> {
                let available = if matches!(self.calls.fetch_add(1, Ordering::AcqRel), 1 | 2) {
                    self.release
                        .lock()
                        .expect("authored probe gate")
                        .recv_timeout(Duration::from_secs(5))
                        .unwrap_or(());
                    0
                } else {
                    self.available
                };
                Ok(CaptureStorageSnapshot::new(available, 0, 0, 0, 0))
            }
        }
        let (release, gate) = mpsc::channel();
        let policy = policy()?;
        let monitor = Arc::new(DelayedMonitor {
            calls: AtomicUsize::new(0),
            release: Mutex::new(gate),
            available: policy.required_start_available_bytes(),
        });
        let dir = tempfile::tempdir()?;
        let lane = crate::GroundworkPipeline::start(
            Arc::new(FilesystemCaptureStorage::new(dir.path())?),
            1,
            1024,
        )?;
        let (mut guard, _) = CaptureRunGuard::start_queued(
            policy,
            monitor,
            &lane.client(),
            Duration::from_millis(250),
        )
        .await?;
        let late = guard
            .check_storage(0, Instant::now() + Duration::from_millis(75))
            .await;
        release.send(())?;
        assert!(matches!(late, Err(StorageObservationError::Deadline)));

        let timed_out = guard
            .check_storage(0, Instant::now() + Duration::from_secs(5))
            .await;
        drop(release);
        assert!(matches!(
            timed_out,
            Err(StorageObservationError::Capture(
                CaptureError::StorageFailure {
                    operation: "capture_storage_observation",
                    ..
                }
            ))
        ));
        assert_eq!(guard.capacity_checks(), 1);
        let fresh = guard
            .check_storage(0, Instant::now() + Duration::from_secs(5))
            .await?;
        assert_eq!(fresh.stop_reason, None);
        assert_eq!(
            fresh.observation.available_bytes,
            policy.required_start_available_bytes()
        );
        assert_eq!(guard.capacity_checks(), 2);
        assert_eq!(lane.shutdown().await?.accepted_records, 0);
        Ok(())
    }

    #[tokio::test]
    async fn exact_warning_and_stop_boundaries_are_distinct()
    -> Result<(), Box<dyn std::error::Error>> {
        let policy = policy()?;
        let monitor = Arc::new(ScriptedMonitor::new(vec![
            CaptureStorageSnapshot::new(policy.required_start_available_bytes(), 0, 0, 0, 0),
            CaptureStorageSnapshot::new(policy.warning_free_bytes(), 0, 0, 0, 0),
            CaptureStorageSnapshot::new(policy.warning_free_bytes() - 1, 0, 0, 0, 0),
            CaptureStorageSnapshot::new(policy.stop_free_bytes(), 0, 0, 0, 0),
        ]));
        let (mut guard, _) = CaptureRunGuard::start(policy, monitor)?;
        assert_eq!(
            guard
                .check_storage(0, tokio::time::Instant::now())
                .await?
                .observation
                .capacity_state,
            CaptureCapacityState::Healthy
        );
        assert_eq!(
            guard
                .check_storage(0, tokio::time::Instant::now())
                .await?
                .observation
                .capacity_state,
            CaptureCapacityState::Degraded
        );
        let stopped = guard.check_storage(0, tokio::time::Instant::now()).await?;
        assert_eq!(
            stopped.observation.capacity_state,
            CaptureCapacityState::Stop
        );
        assert_eq!(
            stopped.stop_reason,
            Some(CaptureRunStopReason::CapacityThreshold)
        );
        Ok(())
    }

    #[tokio::test]
    async fn projected_original_finalized_and_file_budgets_stop_before_write()
    -> Result<(), Box<dyn std::error::Error>> {
        let policy = policy()?;

        let original_monitor = Arc::new(ScriptedMonitor::new(vec![
            CaptureStorageSnapshot::new(policy.required_start_available_bytes(), 0, 0, 0, 0),
            CaptureStorageSnapshot::new(policy.warning_free_bytes(), 0, 0, 0, 0),
        ]));
        let (mut original_guard, _) = CaptureRunGuard::start(policy, original_monitor)?;
        assert_eq!(
            original_guard
                .project_record(
                    0,
                    policy.max_original_payload_bytes(),
                    1,
                    tokio::time::Instant::now()
                )
                .await?
                .stop_reason,
            Some(CaptureRunStopReason::OriginalPayloadByteLimit)
        );

        let finalized_monitor = Arc::new(ScriptedMonitor::new(vec![
            CaptureStorageSnapshot::new(policy.required_start_available_bytes(), 0, 0, 0, 0),
            CaptureStorageSnapshot::new(
                policy.warning_free_bytes(),
                policy.max_finalized_bytes(),
                0,
                2,
                0,
            ),
        ]));
        let (mut finalized_guard, _) = CaptureRunGuard::start(policy, finalized_monitor)?;
        assert_eq!(
            finalized_guard
                .project_record(1, 1, 1, tokio::time::Instant::now())
                .await?
                .stop_reason,
            Some(CaptureRunStopReason::FinalizedByteLimit)
        );

        let file_monitor = Arc::new(ScriptedMonitor::new(vec![
            CaptureStorageSnapshot::new(policy.required_start_available_bytes(), 0, 0, 0, 0),
            CaptureStorageSnapshot::new(
                policy.warning_free_bytes(),
                1,
                0,
                policy.max_file_count(),
                0,
            ),
        ]));
        let (mut file_guard, _) = CaptureRunGuard::start(policy, file_monitor)?;
        assert_eq!(
            file_guard
                .project_record(
                    policy.max_file_count() / 2,
                    1,
                    1,
                    tokio::time::Instant::now()
                )
                .await?
                .stop_reason,
            Some(CaptureRunStopReason::FileCountLimit)
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_temporary_object_is_always_a_fail_closed_runtime_stop()
    -> Result<(), Box<dyn std::error::Error>> {
        let policy = policy()?;
        let monitor = Arc::new(ScriptedMonitor::new(vec![
            CaptureStorageSnapshot::new(policy.required_start_available_bytes(), 0, 0, 0, 0),
            CaptureStorageSnapshot::new(policy.warning_free_bytes(), 0, 1, 0, 1),
        ]));
        let (mut guard, _) = CaptureRunGuard::start(policy, monitor)?;
        assert_eq!(
            guard
                .check_storage(0, tokio::time::Instant::now())
                .await?
                .stop_reason,
            Some(CaptureRunStopReason::TemporaryObjectObserved)
        );
        Ok(())
    }
}
