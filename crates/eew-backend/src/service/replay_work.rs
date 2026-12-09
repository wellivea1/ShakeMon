//! A private forward replay cut, adopted only against its unchanged base.

use super::{
    BackendError, BackendMode, BackendService, ClockRunState, Command, CommandOutcome,
    CommandStatus, ErrorCategory, Recoverability,
};
use eew_protocol::{CommandType, OpaqueId, Sequence};

pub(crate) struct ReplayWork {
    base_epoch: OpaqueId,
    base_sequence: Sequence,
    base_position: u64,
    base_recovery: bool,
    candidate: BackendService,
}

impl ReplayWork {
    pub(crate) fn advance(
        mut self,
        target: u64,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Self, String> {
        self.candidate
            .advance_to_cancellable(target, cancelled)
            .map_err(|e| e.to_string())?;
        self.candidate
            .validate_reconstruction_draft()
            .map_err(|e| e.to_string())?;
        crate::preparation::checkpoint(cancelled).map_err(|e| e.to_string())?;
        Ok(self)
    }
}

impl BackendService {
    pub(crate) fn reject_pending_replay_open(&mut self, command: &Command) -> CommandOutcome {
        self.reject(
            command,
            ErrorCategory::CommandRejected,
            "wait for the requested historical session to open before advancing replay",
            Recoverability::RetrySameConnection,
        )
    }

    pub(crate) fn forward_replay_command(&self, command: &Command) -> bool {
        self.mode == BackendMode::ArchiveReplay
            && (self.run_state == ClockRunState::Paused || self.replay_work_pending)
            && match command.command_type {
                CommandType::Step => true,
                CommandType::Seek => command
                    .arguments
                    .seek_position_ns
                    .is_some_and(|at| at >= self.position_ns),
                _ => false,
            }
    }

    pub(crate) fn admit_replay_work(
        &mut self,
        command: &Command,
    ) -> Result<u64, Box<CommandOutcome>> {
        if let Some(outcome) = self.preflight_command(command) {
            return Err(Box::new(outcome));
        }
        let target = match command.command_type {
            CommandType::Seek => command.arguments.seek_position_ns,
            CommandType::Step => Some(
                self.position_ns
                    .saturating_add(command.arguments.step_duration_ns.unwrap_or(1_000_000_000)),
            ),
            _ => None,
        };
        target.filter(|at| *at >= self.position_ns).ok_or_else(|| {
            Box::new(self.reject(
                command,
                ErrorCategory::CommandRejected,
                "a replay worker requires a forward position",
                Recoverability::RetrySameConnection,
            ))
        })
    }

    pub(crate) fn begin_replay_work(&mut self) -> Result<ReplayWork, BackendError> {
        // One private cut, not a clone of the owner. Immutable archive and body
        // allocations are shared; authorities, receipts and the replay motor
        // stay on the owner. No constructor republishes a synthetic baseline.
        let candidate = Self {
            service_instance_id: self.service_instance_id.clone(),
            stream_epoch: self.stream_epoch.clone(),
            stream_epoch_prefix: self.stream_epoch_prefix.clone(),
            stream_generation: self.stream_generation,
            mode: self.mode,
            producer: self.producer.clone(),
            limits: self.limits,
            publication_clock: self.publication_clock.clone(),
            ntp_clock: self.ntp_clock.clone(),
            publication_gate: self.publication_gate.clone(),
            store: self.store.fork_committed()?,
            scenario: self.scenario.clone(),
            demo_origin: self.demo_origin,
            origin: self.origin,
            position_ns: self.position_ns,
            run_state: self.run_state,
            rate: self.rate,
            replay_motor: None,
            replay_work_pending: false,
            session: self.session.clone(),
            archive_baseline: Vec::new(),
            archive_detections: self.archive_detections.clone(),
            detection_summary: self.detection_summary.clone(),
            feed: self.feed.clone(),
            feed_revision: self.feed_revision,
            completed: super::receipts::Receipts::default(),
            message_counter: 0,
            pending_resnapshot: false,
            sites: self.sites.clone(),
            lifecycle: None,
            decisions: None,
            lifecycle_view_stamp: None,
            decision_view_stamp: None,
            lifecycle_projection_clock: self.lifecycle_projection_clock.clone(),
            owner_view_context: None,
            site_policy: self.site_policy.clone(),
            site_policy_epoch: self.site_policy_epoch.clone(),
            // Draft validation only; the owner writer alone starts/acknowledges
            // checkpoint writes through its publication gate.
            reconstruction_file: self.reconstruction_file.clone(),
            live_station: None,
        };
        Ok(ReplayWork {
            base_epoch: self.stream_epoch.clone(),
            base_sequence: self.sequence(),
            base_position: self.position_ns,
            base_recovery: self.sites.recovery_required(),
            candidate,
        })
    }

    pub(crate) fn set_replay_work_pending(&mut self, pending: bool) {
        if self.replay_work_pending && !pending {
            // Cancellation/failure must not turn computation time into a replay
            // backlog. A bad clock retains the normal explicit-play latch.
            if let Err(error) = self.rebase_replay() {
                tracing::warn!(%error, "replay clock could not resume after worker completion");
            }
        }
        self.replay_work_pending = pending;
    }

    pub(crate) fn finish_replay_work(
        &mut self,
        command: &Command,
        work: Result<ReplayWork, String>,
    ) -> CommandOutcome {
        if let Some(outcome) = self.preflight_command(command) {
            return outcome;
        }
        let result = work.and_then(|mut work| {
            if self.stream_epoch != work.base_epoch || self.sequence() != work.base_sequence
                || self.position_ns != work.base_position || self.sites.recovery_required() != work.base_recovery {
                return Err("replay inputs changed while the forward cut was being computed; retry from the current snapshot".to_owned());
            }
            // All fallible clock/publication checks precede owner mutation.
            let clock = self.prepare_worker_clock().map_err(|e| e.to_string())?;
            work.candidate.validate_snapshot_cut().map_err(|e| e.to_string())?;
            self.store = work.candidate.store;
            self.site_policy = work.candidate.site_policy;
            self.position_ns = work.candidate.position_ns;
            if self.position_ns >= self.replay_duration_ns() {
                self.run_state = ClockRunState::Paused;
            }
            self.install_control_clock(clock);
            self.pending_resnapshot = false;
            Ok(())
        });
        if let Err(reason) = result {
            return self.reject(
                command,
                ErrorCategory::CommandRejected,
                &reason,
                Recoverability::RequestResnapshot,
            );
        }
        let outcome = CommandOutcome {
            result: self.completed_result(command, None),
            delta: None,
            snapshot: Some(self.snapshot()),
        };
        debug_assert_eq!(outcome.result.status, CommandStatus::Completed);
        self.remember(command, &outcome);
        outcome
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::{publication_tests::authored_policy_backend, tests::command};
    use eew_protocol::{CommandArguments, Operation, Revision};

    fn backend() -> BackendService {
        let mut backend = authored_policy_backend();
        backend.archive_detections = crate::replay_schedule::retain(
            [
                (2_000_000_000, 1.1),
                (4_000_000_000, 0.1),
                (6_000_000_000, 1.2),
            ]
            .into_iter()
            .enumerate()
            .map(|(i, (at_ns, value))| {
                let mut envelope = crate::site::motion::tests::direct_parent(value);
                envelope.revision = Revision::new(u64::try_from(i + 1).unwrap()).unwrap();
                envelope.payload["revision"] = serde_json::json!(i + 1);
                crate::ScheduledProduct {
                    at_ns,
                    operation: Operation::Upsert,
                    envelope,
                }
            })
            .collect(),
            &|| false,
        )
        .unwrap();
        backend
    }

    fn seek() -> Command {
        command(
            "worker.seek",
            CommandType::Seek,
            CommandArguments {
                seek_position_ns: Some(8_000_000_000),
                ..Default::default()
            },
        )
    }

    fn products(backend: &BackendService) -> Vec<eew_protocol::ProductEnvelope> {
        backend.store.products().into_iter().cloned().collect()
    }

    #[test]
    fn private_forward_work_matches_inline_native_policy_and_journal_cut() {
        let mut inline = backend();
        let mut owner = backend();
        let request = seek();
        assert_eq!(
            inline.handle(&request).unwrap().result.status,
            CommandStatus::Completed
        );
        let work = owner
            .begin_replay_work()
            .unwrap()
            .advance(8_000_000_000, &|| false)
            .unwrap();
        // Read responses accepted during computation must not be overwritten.
        let prior_message = owner.snapshot().message_id;
        let pause = command("during.pause", CommandType::Pause, Default::default());
        owner.handle(&pause).unwrap();
        let result = owner.finish_replay_work(&request, Ok(work));
        assert_eq!(result.result.status, CommandStatus::Completed);
        assert_ne!(result.snapshot.as_ref().unwrap().message_id, prior_message);
        assert_eq!(
            owner.handle(&pause).unwrap().result.status,
            CommandStatus::Completed
        );
        assert_eq!(products(&owner), products(&inline));
        assert_eq!(owner.site_policy_epoch, inline.site_policy_epoch);
        let mut owner_snapshot = owner.snapshot();
        let inline_snapshot = inline.snapshot();
        owner_snapshot.message_id = inline_snapshot.message_id.clone();
        assert_eq!(owner_snapshot, inline_snapshot);
        assert_eq!(owner.sequence(), inline.sequence());
        assert_eq!(
            owner.store.journal().retained_bytes(),
            inline.store.journal().retained_bytes()
        );
        let earliest = inline.store.journal().earliest_retained_sequence();
        assert_eq!(owner.store.journal().earliest_retained_sequence(), earliest);
        assert_eq!(
            owner.store.journal().entries_after(earliest).unwrap(),
            inline.store.journal().entries_after(earliest).unwrap()
        );
        assert_eq!(
            serde_json::to_value(owner.site_policy.as_ref().unwrap().recorded_context()).unwrap(),
            serde_json::to_value(inline.site_policy.as_ref().unwrap().recorded_context()).unwrap()
        );
    }

    #[test]
    fn stale_or_cancelled_forward_work_never_adopts_a_prefix() {
        for recovery in [false, true] {
            let mut owner = backend();
            let work = owner
                .begin_replay_work()
                .unwrap()
                .advance(8_000_000_000, &|| false)
                .unwrap();
            if recovery {
                owner.sites.latch_recovery();
            } else {
                let mut feed = owner.feed.clone();
                feed.revision = feed.revision.next().unwrap();
                owner.publish(vec![(Operation::Upsert, feed)]).unwrap();
            }
            let before = products(&owner);
            let sequence = owner.sequence();
            let result = owner.finish_replay_work(&seek(), Ok(work));
            assert_eq!(result.result.status, CommandStatus::Rejected);
            assert_eq!(products(&owner), before);
            assert_eq!(owner.sequence(), sequence);
            assert_eq!(owner.position_ns(), 0);
        }
        let mut owner = backend();
        let before = products(&owner);
        let work = owner
            .begin_replay_work()
            .unwrap()
            .advance(8_000_000_000, &|| true);
        assert!(work.is_err());
        assert_eq!(
            owner.finish_replay_work(&seek(), work).result.status,
            CommandStatus::Rejected
        );
        assert_eq!(products(&owner), before);
    }

    #[tokio::test]
    async fn host_expiry_remains_live_and_its_new_view_rejects_stale_forward_work()
    -> Result<(), Box<dyn std::error::Error>> {
        use eew_core::{EventBirth, EventLifecycleCommand, EventLifecycleState, ManualClock};
        use eew_domain::{ContentHash, DurationNanos, MonotonicTimestamp, ServerReceiptTimestamp};
        let directory = tempfile::tempdir()?;
        let mut owner = backend();
        let clock = std::sync::Arc::new(ManualClock::new(
            ServerReceiptTimestamp::new(owner.origin.utc()),
            MonotonicTimestamp::from_nanos(10),
        ));
        let mut events = crate::lifecycle::BackendLifecycle::open_or_create(
            directory.path().join("events"),
            crate::lifecycle::tests::settings(),
            ContentHash::from_bytes([1; 32]),
            ContentHash::from_bytes([2; 32]),
            clock.clone(),
        )?;
        events.submit(EventLifecycleCommand::Birth(EventBirth {
            evidence_refs: vec![ContentHash::from_bytes([5; 32])],
            lease: DurationNanos::from_nanos(1_000_000_000),
        }))?;
        crate::lifecycle::tests::completed(&mut events).await?;
        // An already admitted demo authority survives later archive activation;
        // its host leases still run although new producer actions are gated.
        owner.mode = BackendMode::OfflineDemo;
        owner.attach_lifecycle(events)?;
        owner.mode = BackendMode::ArchiveReplay;
        let work = owner.begin_replay_work()?.advance(8_000_000_000, &|| false);
        owner.set_replay_work_pending(true);
        clock.advance(DurationNanos::from_nanos(2_000_000_000))?;
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                owner.drive_execution()?;
                if owner
                    .lifecycle()
                    .ok_or("events")?
                    .records()
                    .all(|r| r.state == EventLifecycleState::Expired)
                {
                    return Ok::<_, Box<dyn std::error::Error>>(());
                }
                tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            }
        })
        .await??;
        let before = products(&owner);
        owner.set_replay_work_pending(false);
        assert_eq!(
            owner.finish_replay_work(&seek(), work).result.status,
            CommandStatus::Rejected
        );
        assert_eq!(products(&owner), before);
        assert_eq!(owner.position_ns(), 0);
        owner.close_lifecycle().await?;
        Ok(())
    }

    #[test]
    fn pending_forward_cut_keeps_control_responsive_and_excludes_compute_time_from_motor() {
        use eew_core::ManualClock;
        use eew_domain::{DurationNanos, MonotonicTimestamp, ServerReceiptTimestamp};
        let mut owner = backend();
        let clock = ManualClock::new(
            ServerReceiptTimestamp::new(owner.origin.utc()),
            MonotonicTimestamp::from_nanos(0),
        );
        owner
            .enable_backend_replay(std::sync::Arc::new(clock.clone()))
            .unwrap();
        let work = owner
            .begin_replay_work()
            .unwrap()
            .advance(8_000_000_000, &|| false)
            .unwrap();
        owner.set_replay_work_pending(true);
        owner
            .handle(&command(
                "during.play",
                CommandType::Play,
                Default::default(),
            ))
            .unwrap();
        owner
            .handle(&command(
                "during.rate",
                CommandType::SetRate,
                CommandArguments {
                    rate: Some(eew_protocol::Rate {
                        numerator: 2,
                        denominator: 1,
                    }),
                    ..Default::default()
                },
            ))
            .unwrap();
        clock
            .advance(DurationNanos::from_nanos(43_000_000_000))
            .unwrap();
        assert!(owner.drive_execution().unwrap().is_empty());
        assert_eq!(owner.position_ns(), 0);
        assert_eq!(owner.clock().state, ClockRunState::Paused);
        owner.set_replay_work_pending(false);
        let result = owner.finish_replay_work(&seek(), Ok(work));
        assert_eq!(result.result.status, CommandStatus::Completed);
        assert_eq!(owner.clock().rate.numerator, 2);
        assert_eq!(owner.clock().state, ClockRunState::Running);
        owner.drive_execution().unwrap();
        assert_eq!(owner.position_ns(), 8_000_000_000);
        clock
            .advance(DurationNanos::from_nanos(100_000_000))
            .unwrap();
        owner.drive_execution().unwrap();
        assert_eq!(owner.position_ns(), 8_200_000_000);
    }

    #[test]
    fn bad_owner_clock_rejects_completed_work_before_any_adoption() {
        use std::sync::atomic::{AtomicBool, Ordering};
        struct FaultClock {
            good: AtomicBool,
            reading: eew_core::ClockReading,
        }
        impl eew_core::Clock for FaultClock {
            fn now(&self) -> Result<eew_core::ClockReading, eew_core::ClockError> {
                if self.good.load(Ordering::SeqCst) {
                    Ok(self.reading)
                } else {
                    Err(eew_core::ClockError::Overflow)
                }
            }
        }
        let mut owner = backend();
        let clock = std::sync::Arc::new(FaultClock {
            good: AtomicBool::new(true),
            reading: eew_core::ClockReading {
                utc: eew_domain::ServerReceiptTimestamp::new(owner.origin.utc()),
                monotonic: eew_domain::MonotonicTimestamp::from_nanos(10),
            },
        });
        owner.enable_backend_replay(clock.clone()).unwrap();
        let work = owner
            .begin_replay_work()
            .unwrap()
            .advance(8_000_000_000, &|| false)
            .unwrap();
        let before = products(&owner);
        let sequence = owner.sequence();
        clock.good.store(false, Ordering::SeqCst);
        assert_eq!(
            owner.finish_replay_work(&seek(), Ok(work)).result.status,
            CommandStatus::Rejected
        );
        assert_eq!(products(&owner), before);
        assert_eq!(owner.sequence(), sequence);
        assert_eq!(owner.position_ns(), 0);
        assert_eq!(owner.run_state(), ClockRunState::Paused);
    }
}
