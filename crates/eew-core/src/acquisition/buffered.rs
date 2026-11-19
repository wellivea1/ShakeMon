//! Bounded read-ahead for explicitly selected finite regional capture modes.
//! The controller owns one actual writer operation, its FIFO and station cursors.
//! Network receipt continues within the registered exposure and queue budgets.

use std::{
    collections::{BTreeMap, VecDeque},
    future::Future,
    sync::Arc,
};

use eew_capture::CaptureFormatV1StorageBudget;
use eew_domain::TransportSessionId;
use eew_ingest::{
    ExactSeedLinkFrame, FrameReadError, ResumeState, SeedLinkSession, SeedLinkStationKey,
    SeedLinkTransportError, SequenceDisposition, SequenceTracker,
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::watch,
    time::Instant,
};

use super::{
    AcquisitionError, CaptureWindow, FrameOrder, GuardedAwait, SeedLinkCaptureEvent,
    SeedLinkCaptureLimit, SeedLinkCaptureSummary, SessionArgs, SessionEnd, await_guarded,
    is_overlap, record_excluded_frame, record_probe_failure, record_skipped, record_storage_check,
    shutdown_requested,
};
use crate::{
    CaptureRunStopReason, Clock, InputPersistence, PipelineClient, PipelineError, PreparedRawInput,
    ValidatedCaptureRunPolicy, ValidatedSeedLinkProvider, capture_run::CaptureRunGuard,
    pipeline::StorageObservationError,
};

struct Packet {
    input: PreparedRawInput,
    order: FrameOrder,
    admitted: Instant,
}

struct Intake<'a, S, F, H> {
    profile: &'a ValidatedSeedLinkProvider,
    session_id: &'a TransportSessionId,
    session: &'a mut SeedLinkSession<S>,
    clock: &'a dyn Clock,
    shutdown: &'a mut watch::Receiver<bool>,
    summary: &'a mut SeedLinkCaptureSummary,
    observe: &'a mut F,
    provisional: Option<&'a mut H>,
    deadline: Instant,
    policy: ValidatedCaptureRunPolicy,
    frame_limit: SeedLinkCaptureLimit,
    slots: usize,
    queued: VecDeque<Packet>,
    // Include the head removed from queued for its in-flight write.
    outstanding: usize,
    payload_bytes: u64,
    finalized_reservation: u64,
    next_maximum: CaptureFormatV1StorageBudget,
    confirmed: &'a mut SequenceTracker,
    confirmed_payloads: &'a mut BTreeMap<String, [u8; 32]>,
    resume: &'a mut ResumeState,
    held_repeat: Option<(ExactSeedLinkFrame, crate::ClockReading)>,
    observed: SequenceTracker,
    latest: BTreeMap<String, [u8; 32]>,
    end: Option<SessionEnd>,
    failure: Option<AcquisitionError>,
    head_admitted: Option<Instant>,
    waiting: Option<&'static str>,
}

pub(super) async fn run<S, F, H>(
    args: SessionArgs<'_, S, F>,
    pipeline: &PipelineClient,
    window: &mut CaptureWindow<H>,
) -> Result<SessionEnd, AcquisitionError>
where
    S: AsyncRead + AsyncWrite + Unpin,
    F: FnMut(&SeedLinkCaptureEvent),
    H: FnMut(
        Option<&SeedLinkStationKey>,
        Option<&SequenceDisposition>,
        &PreparedRawInput,
        &InputPersistence,
    ),
{
    let SessionArgs {
        profile,
        clock,
        limit,
        session_id,
        session,
        resume,
        sequences,
        latest_payload,
        summary,
        shutdown,
        timers,
        guard,
        observe,
    } = args;
    let maximum = profile.session().frame_limits().max_frame_bytes();
    let mut intake = Intake {
        profile,
        session_id,
        session,
        clock,
        shutdown,
        summary,
        observe,
        provisional: window.provisional.as_mut(),
        deadline: timers.deadline,
        policy: guard.policy(),
        frame_limit: limit,
        slots: window.limit,
        queued: VecDeque::new(),
        outstanding: 0,
        payload_bytes: 0,
        finalized_reservation: 0,
        next_maximum: CaptureFormatV1StorageBudget::for_payload_bytes(maximum)
            .map_err(PipelineError::from)?,
        observed: sequences.clone(),
        latest: latest_payload.clone(),
        confirmed: sequences,
        confirmed_payloads: latest_payload,
        resume,
        held_repeat: None,
        end: None,
        failure: None,
        head_admitted: None,
        waiting: None,
    };
    if intake.provisional.is_some() {
        intake.summary.schema_version = "eew.seedlink.capture.summary/5";
        intake.summary.shadow_pending_limit = Some(window.limit);
    }
    loop {
        if let Some(error) = intake.failure.take() {
            intake.discard_queue(CaptureRunStopReason::CaptureIntakeStopped)?;
            return Err(error);
        }
        if let Some(packet) = intake.queued.pop_front() {
            let result = intake.persist(&packet, pipeline, guard).await;
            match result {
                Ok(None) => continue,
                Ok(Some(end)) => {
                    intake.discard_queue(end.unwritten_frame_reason())?;
                    return intake.failure.take().map_or(Ok(end), Err);
                }
                Err(error) => {
                    intake.discard_queue(CaptureRunStopReason::CaptureIntakeStopped)?;
                    return Err(intake.failure.take().unwrap_or(error));
                }
            }
        }
        // Every predecessor now has a real receipt. Resolve a wire repeat
        // withheld before raw admission against that confirmed prefix.
        if let Some((frame, reading)) = intake.held_repeat.take() {
            let order =
                FrameOrder::classify(profile, &frame, intake.confirmed, intake.confirmed_payloads)?;
            if let Some(sequence) = order.skip {
                record_skipped(
                    intake.summary,
                    session_id,
                    frame.sequence(),
                    sequence,
                    intake.observe,
                );
            } else {
                intake.stage(frame, reading, order)?;
                continue;
            }
        }
        intake.check_limits();
        if let Some(end) = intake.end.take() {
            return Ok(end);
        }
        let read = await_guarded(
            intake.session.next_frame(),
            timers,
            guard,
            intake.summary,
            intake.shutdown,
            intake.observe,
        )
        .await;
        match read {
            GuardedAwait::Completed(result) => intake.receive(result),
            GuardedAwait::Shutdown => intake.interrupt(SessionEnd::Shutdown),
            GuardedAwait::DurationLimit => intake.interrupt(SessionEnd::DurationLimit),
            GuardedAwait::RunSafety(reason) => intake.interrupt(SessionEnd::RunSafety(reason)),
        }
    }
}

impl<S, F, H> Intake<'_, S, F, H>
where
    S: AsyncRead + AsyncWrite + Unpin,
    F: FnMut(&SeedLinkCaptureEvent),
    H: FnMut(
        Option<&SeedLinkStationKey>,
        Option<&SequenceDisposition>,
        &PreparedRawInput,
        &InputPersistence,
    ),
{
    fn interrupt(&mut self, end: SessionEnd) {
        self.summary.unresolved_transport_boundaries = self
            .summary
            .unresolved_transport_boundaries
            .saturating_add(1);
        self.end = Some(end);
    }

    fn check_limits(&mut self) {
        if self.end.is_some() || self.failure.is_some() {
            return;
        }
        let confirmed = self.summary.captured_frames;
        let ingress_full = self.summary.development.as_ref().is_some_and(|dev| {
            self.summary.received_frames >= dev.maximum_received_frames
                || dev
                    .received_bytes
                    .saturating_add(self.next_maximum.original_payload_bytes())
                    > dev.maximum_received_bytes
        });
        if ingress_full {
            self.end = Some(SessionEnd::IngressLimit);
        } else if self.frame_limit.reached(confirmed) {
            self.end = Some(SessionEnd::FrameLimit);
        } else if confirmed >= self.policy.max_records() {
            self.end = Some(SessionEnd::RegisteredRecordLimit);
        } else if shutdown_requested(self.shutdown) {
            self.interrupt(SessionEnd::Shutdown);
        } else if Instant::now() >= self.deadline {
            self.interrupt(SessionEnd::DurationLimit);
        }
    }

    fn pause_reason(&self) -> Option<&'static str> {
        if self.held_repeat.is_some() {
            return Some("awaiting_overlap_confirmation");
        }
        let projected_records = self
            .summary
            .captured_frames
            .saturating_add(self.outstanding as u64);
        if self.frame_limit.reached(projected_records)
            || projected_records >= self.policy.max_records()
        {
            return Some("remaining_record_budget_reserved");
        }
        if self.outstanding >= self.slots {
            return Some("pending_input_limit");
        }
        let fits = self
            .summary
            .captured_original_payload_bytes
            .saturating_add(self.payload_bytes)
            .saturating_add(self.next_maximum.original_payload_bytes())
            <= self.policy.max_original_payload_bytes()
            && self
                .summary
                .finalized_bytes
                .saturating_add(self.finalized_reservation)
                .saturating_add(self.next_maximum.worst_case_finalized_bytes())
                <= self.policy.max_finalized_bytes()
            && self
                .summary
                .captured_frames
                .saturating_add(self.outstanding as u64)
                .saturating_add(1)
                .saturating_mul(2)
                <= self.policy.max_file_count();
        (!fits).then_some("remaining_capture_budget_reserved")
    }

    /// Poll an ordered I/O operation and the same negotiated stream. Its
    /// partial packet and original frame deadline survive each I/O completion.
    async fn during_io<T>(&mut self, operation: impl Future<Output = T>) -> T {
        tokio::pin!(operation);
        loop {
            self.check_limits();
            if self.end.is_some() || self.failure.is_some() {
                return operation.await;
            }
            if let Some(reason) = self.pause_reason() {
                if self.waiting != Some(reason) {
                    let oldest = self
                        .head_admitted
                        .or_else(|| self.queued.front().map(|p| p.admitted));
                    let session_id = self.session_id.as_str().to_owned();
                    let oldest_pending_nanos = oldest.map_or(0, elapsed_nanos);
                    let event = if self.provisional.is_some() {
                        SeedLinkCaptureEvent::ShadowIntakeWaiting {
                            session_id,
                            reason,
                            pending_inputs: self.outstanding,
                            pending_payload_bytes: self.payload_bytes,
                            oldest_pending_nanos,
                        }
                    } else {
                        SeedLinkCaptureEvent::VerifiedIntakeWaiting {
                            session_id,
                            reason,
                            pending_inputs: self.outstanding,
                            pending_payload_bytes: self.payload_bytes,
                            oldest_pending_nanos,
                        }
                    };
                    (self.observe)(&event);
                    self.waiting = Some(reason);
                }
                return operation.await;
            }
            self.waiting = None;
            tokio::select! { biased;
                completed = &mut operation => return completed,
                change = self.shutdown.changed() => {
                    if change.is_err() || shutdown_requested(self.shutdown) { self.interrupt(SessionEnd::Shutdown); }
                }
                () = tokio::time::sleep_until(self.deadline) => self.interrupt(SessionEnd::DurationLimit),
                frame = self.session.next_frame() => self.receive(frame),
            }
        }
    }

    fn receive(&mut self, result: Result<ExactSeedLinkFrame, SeedLinkTransportError>) {
        match result {
            Ok(frame) => {
                if let Err(error) = self.admit(frame) {
                    self.failure = Some(error);
                }
            }
            Err(error) => self.end = Some(SessionEnd::Transport(error)),
        }
    }

    fn admit(&mut self, frame: ExactSeedLinkFrame) -> Result<(), AcquisitionError> {
        let reading = self.clock.now();
        self.summary.received_frames = self.summary.received_frames.checked_add(1).ok_or(
            AcquisitionError::RunAccountingOverflow {
                field: "received_frames",
            },
        )?;
        let bytes = frame.raw_bytes().len();
        (self.observe)(&SeedLinkCaptureEvent::FrameReceived {
            session_id: self.session_id.as_str().to_owned(),
            wire_sequence: frame.sequence(),
            original_payload_bytes: bytes,
        });
        let reading = reading?;
        if let Some(dev) = &mut self.summary.development {
            dev.received_bytes = dev.received_bytes.saturating_add(bytes as u64);
        }
        let order = FrameOrder::classify(self.profile, &frame, &self.observed, &self.latest)?;
        if let Some(sequence) = order.skip {
            let proven = order.station_id.as_ref().is_some_and(|station| {
                self.confirmed.highest_seen(station) == Some(frame.sequence())
                    && self.confirmed_payloads.get(station) == Some(&order.payload_hash)
            });
            if proven {
                record_skipped(
                    self.summary,
                    self.session_id,
                    frame.sequence(),
                    sequence,
                    self.observe,
                );
            } else {
                // This is still an original complete frame. Stop read-ahead
                // until the previous matching occurrence is actually durable.
                self.held_repeat = Some((frame, reading));
            }
            return Ok(());
        }
        self.stage(frame, reading, order)
    }

    fn stage(
        &mut self,
        frame: ExactSeedLinkFrame,
        reading: crate::ClockReading,
        order: FrameOrder,
    ) -> Result<(), AcquisitionError> {
        let input = PreparedRawInput::new(Arc::new(order.stamp(
            self.profile,
            self.session_id,
            reading,
            &frame,
        )?))
        .map_err(PipelineError::from)?;
        if let Some(station) = &order.station_id {
            self.observed.observe(station, frame.sequence())?;
            if !is_overlap(order.disposition) {
                self.latest.insert(station.clone(), order.payload_hash);
            }
        }
        self.outstanding += 1;
        self.payload_bytes += input.plan().payload_size_bytes();
        self.finalized_reservation += input.plan().storage_budget().worst_case_finalized_bytes();
        let packet = Packet {
            input,
            order,
            admitted: Instant::now(),
        };
        let slot = self.queued.len();
        self.queued.push_back(packet);
        if let Some(observer) = self.provisional.as_mut() {
            let admitted = &self.queued[slot];
            observer(
                admitted.order.station_key.as_ref(),
                admitted.order.disposition.as_ref(),
                &admitted.input,
                &InputPersistence::Pending,
            );
            self.summary.maximum_shadow_pending =
                self.summary.maximum_shadow_pending.max(self.outstanding);
        }
        if let Some(intake) = &mut self.summary.verified_intake {
            intake.maximum_pending = intake.maximum_pending.max(self.outstanding);
        }
        Ok(())
    }

    fn notice(&mut self, packet: &Packet, status: &InputPersistence) {
        let age = elapsed_nanos(packet.admitted);
        if let Some(observer) = self.provisional.as_mut() {
            self.summary.maximum_shadow_ack_wait_nanos =
                self.summary.maximum_shadow_ack_wait_nanos.max(age);
            observer(
                packet.order.station_key.as_ref(),
                packet.order.disposition.as_ref(),
                &packet.input,
                status,
            );
        }
        if let Some(intake) = &mut self.summary.verified_intake {
            intake.maximum_ack_wait_nanos = intake.maximum_ack_wait_nanos.max(age);
        }
    }

    fn refuse(
        &mut self,
        packet: &Packet,
        reason: CaptureRunStopReason,
        detail: String,
    ) -> Result<(), AcquisitionError> {
        self.notice(
            packet,
            &InputPersistence::Failed(PipelineError::StagedInputNotWritten { reason: detail }),
        );
        record_excluded_frame(
            self.summary,
            self.session_id,
            packet.input.record().metadata().identity().sequence().get(),
            packet.input.plan().payload_size_bytes(),
            reason,
            self.observe,
        )
    }

    fn discard_queue(&mut self, reason: CaptureRunStopReason) -> Result<(), AcquisitionError> {
        while let Some(packet) = self.queued.pop_front() {
            self.refuse(
                &packet,
                reason,
                format!("earlier ordered admission stopped: {reason:?}"),
            )?;
        }
        if let Some((frame, _)) = self.held_repeat.take() {
            record_excluded_frame(
                self.summary,
                self.session_id,
                frame.sequence(),
                frame.raw_bytes().len() as u64,
                reason,
                self.observe,
            )?;
        }
        Ok(())
    }

    fn refuse_elapsed(
        &mut self,
        packet: &Packet,
        deadline: Instant,
        detail: &str,
    ) -> Result<Option<SessionEnd>, AcquisitionError> {
        self.refuse(
            packet,
            CaptureRunStopReason::CaptureIntakeStopped,
            detail.to_owned(),
        )?;
        if deadline == self.deadline {
            return Ok(Some(SessionEnd::DurationLimit));
        }
        Err(PipelineError::StagedInputNotWritten {
            reason: detail.to_owned(),
        }
        .into())
    }

    async fn persist(
        &mut self,
        packet: &Packet,
        pipeline: &PipelineClient,
        guard: &mut CaptureRunGuard,
    ) -> Result<Option<SessionEnd>, AcquisitionError> {
        let deadline = self
            .deadline
            .min(packet.admitted + crate::DEVELOPMENT_CAPTURE_DRAIN_TIMEOUT);
        self.head_admitted = Some(packet.admitted);
        if Instant::now() >= deadline {
            return self.refuse_elapsed(
                packet,
                deadline,
                "raw intake deadline elapsed before storage check",
            );
        }
        let before = guard.project_record(
            self.summary.captured_frames,
            self.summary.captured_original_payload_bytes,
            packet.input.record().payload().len(),
            deadline,
        );
        let stopped = match self.during_io(before).await {
            Ok(check) => {
                record_storage_check(self.summary, guard, check, "before_record", self.observe)
                    .map(SessionEnd::RunSafety)
            }
            Err(StorageObservationError::Deadline) if deadline == self.deadline => {
                return self.refuse_elapsed(
                    packet,
                    deadline,
                    "run duration elapsed during storage check",
                );
            }
            Err(error) => Some(SessionEnd::RunSafety(record_probe_failure(
                self.summary,
                &error.into_capture_error(),
                "before_record",
                self.observe,
            ))),
        };
        if let Some(end) = stopped {
            let reason = end.unwritten_frame_reason();
            self.refuse(packet, reason, format!("storage check: {reason:?}"))?;
            return Ok(Some(end));
        }
        if let Some(error) = self.failure.take() {
            self.refuse(
                packet,
                CaptureRunStopReason::CaptureIntakeStopped,
                "intake authority failed before write".to_owned(),
            )?;
            return Err(error);
        }
        if Instant::now() >= deadline {
            return self.refuse_elapsed(
                packet,
                deadline,
                "raw intake deadline elapsed before write",
            );
        }
        let mut attempt = pipeline.offer_prepared(&packet.input);
        let outcome = self
            .during_io(async {
                attempt.resolve_by(deadline).await;
                attempt.into_outcome()
            })
            .await;
        if let InputPersistence::Failed(error) = outcome {
            self.refuse(
                packet,
                CaptureRunStopReason::CaptureIntakeStopped,
                error.to_string(),
            )?;
            return Err(error.into());
        }
        self.notice(packet, &outcome);
        let receipt = match outcome {
            InputPersistence::Committed(receipt) => *receipt,
            InputPersistence::OutcomeUnknown(PipelineError::AcknowledgementDeadline) => {
                return Err(AcquisitionError::PersistenceDeadline);
            }
            InputPersistence::OutcomeUnknown(error) => return Err(error.into()),
            InputPersistence::Pending | InputPersistence::Failed(_) => {
                return Err(PipelineError::ResponseClosed.into());
            }
        };
        let raw = packet.input.record();
        let frame = eew_ingest::parse_exact_frame(
            self.profile.session().protocol(),
            raw.payload(),
            self.profile.session().frame_limits(),
        )
        .map_err(FrameReadError::from)
        .map_err(SeedLinkTransportError::from)?;
        self.head_admitted = None;
        self.outstanding -= 1;
        self.payload_bytes -= packet.input.plan().payload_size_bytes();
        packet.order.confirm(
            self.profile,
            self.session_id,
            &frame,
            raw.metadata().arrival_utc(),
            raw.metadata().identity().source(),
            receipt,
            self.resume,
            self.confirmed,
            self.confirmed_payloads,
            self.summary,
            self.observe,
        )?;
        let after = guard.check_storage(self.summary.captured_frames, self.deadline);
        let stopped = match self.during_io(after).await {
            Ok(check) => {
                record_storage_check(self.summary, guard, check, "after_capture", self.observe)
                    .map(SessionEnd::RunSafety)
            }
            Err(StorageObservationError::Deadline) => Some(SessionEnd::DurationLimit),
            Err(StorageObservationError::Capture(error)) => Some(SessionEnd::RunSafety(
                record_probe_failure(self.summary, &error, "after_capture", self.observe),
            )),
        };
        self.finalized_reservation -= packet
            .input
            .plan()
            .storage_budget()
            .worst_case_finalized_bytes();
        Ok(stopped)
    }
}

fn elapsed_nanos(since: Instant) -> u64 {
    u64::try_from(since.elapsed().as_nanos()).unwrap_or(u64::MAX)
}
