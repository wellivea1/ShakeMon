//! Backend replay progression in an injected process-monotonic domain.

use super::{BackendError, BackendService};
use eew_core::Clock;
use eew_domain::MonotonicTimestamp;
use eew_protocol::{ClockRunState, Command, CommandType, Delta, Rate};
use std::sync::Arc;

#[derive(Clone)]
pub(super) struct ReplayMotor {
    clock: Arc<dyn Clock>,
    anchor: MonotonicTimestamp,
    position_ns: u64,
    rate: Rate,
    last: MonotonicTimestamp,
}

impl ReplayMotor {
    fn read(&mut self) -> Result<MonotonicTimestamp, BackendError> {
        let now = self
            .clock
            .now()
            .map_err(BackendError::ReplayClock)?
            .monotonic;
        if now < self.last {
            return Err(BackendError::ReplayClockMovedBackwards {
                previous_nanos: self.last.nanos(),
                observed_nanos: now.nanos(),
            });
        }
        self.last = now;
        Ok(now)
    }

    fn rebase(&mut self, position_ns: u64, rate: Rate) -> Result<(), BackendError> {
        self.anchor = self.read()?;
        self.position_ns = position_ns;
        self.rate = rate;
        Ok(())
    }

    fn target(&mut self) -> Result<u64, BackendError> {
        let now = self.read()?;
        Ok(self.target_at(now))
    }

    fn target_at(&self, now: MonotonicTimestamp) -> u64 {
        let elapsed = now.nanos() - self.anchor.nanos();
        // Compute from one anchor, retaining fractional-rate progress across
        // arbitrarily small servicing intervals. UTC never enters the arithmetic.
        let scaled = u128::from(elapsed) * u128::from(self.rate.numerator)
            / u128::from(self.rate.denominator);
        self.position_ns
            .saturating_add(u64::try_from(scaled).unwrap_or(u64::MAX))
    }
}

impl BackendService {
    /// Enable backend-owned replay progression. The daemon supplies the clock;
    /// IO-free component callers can continue using explicit positions.
    ///
    /// # Errors
    /// Returns an error when the injected clock cannot produce a reading.
    pub fn enable_backend_replay(&mut self, clock: Arc<dyn Clock>) -> Result<(), BackendError> {
        let now = clock.now().map_err(BackendError::ReplayClock)?.monotonic;
        self.replay_motor = Some(ReplayMotor {
            clock,
            anchor: now,
            position_ns: self.position_ns,
            rate: self.rate,
            last: now,
        });
        Ok(())
    }

    /// Whether the backend execution loop has work to service while idle.
    #[must_use]
    pub fn execution_tick_needed(&self) -> bool {
        self.lifecycle.is_some()
            || self.decisions.is_some()
            || self.live_station.is_some()
            || (!self.replay_work_pending
                && self.replay_motor.is_some()
                && self.run_state == ClockRunState::Running)
    }

    /// Service independent authorities and backend replay time in wire order.
    ///
    /// # Errors
    /// Returns an owner/publication error. Replay clock failure pauses playback;
    /// an explicit play after clock recovery is required to resume it.
    pub fn drive_execution(&mut self) -> Result<Vec<Delta>, BackendError> {
        let mut deltas = Vec::with_capacity(2);
        if let Some(delta) = self.drive_lifecycle()? {
            deltas.push(delta);
        }
        if let Some(delta) = self.drive_backend_replay()? {
            deltas.push(delta);
        }
        Ok(deltas)
    }

    fn drive_backend_replay(&mut self) -> Result<Option<Delta>, BackendError> {
        if self.replay_work_pending {
            return Ok(None);
        }
        let Some(motor) = &mut self.replay_motor else {
            return Ok(None);
        };
        if self.mode == eew_protocol::BackendMode::LiveShadow
            || self.run_state != ClockRunState::Running
        {
            return Ok(None);
        }
        let target = match motor.target() {
            Ok(target) => target,
            Err(error) => {
                self.run_state = ClockRunState::Paused;
                return Err(error);
            }
        };
        let delta = match self.advance_to(target) {
            Ok(delta) => delta,
            Err(error) => {
                self.run_state = ClockRunState::Paused;
                return Err(error);
            }
        };
        if self.position_ns >= self.replay_duration_ns() {
            self.run_state = ClockRunState::Paused;
        }
        Ok(delta.or_else(|| Some(self.clock_delta())))
    }

    pub(super) fn settle_replay_control(
        &mut self,
        command: &Command,
    ) -> Result<(Option<Delta>, Option<ReplayMotor>), BackendError> {
        let admitted = match command.command_type {
            CommandType::Play
            | CommandType::Pause
            | CommandType::Step
            | CommandType::Reset
            | CommandType::LoadBundledScenario => true,
            CommandType::Seek => command.arguments.seek_position_ns.is_some(),
            CommandType::SetRate => command
                .arguments
                .rate
                .is_some_and(|r| r.numerator != 0 && r.denominator != 0),
            _ => false,
        };
        if !admitted {
            return Ok((None, None));
        }
        let Some(mut prepared) = self.replay_motor.clone() else {
            return Ok((None, None));
        };
        let now = match prepared.read() {
            Ok(now) => now,
            Err(error) => {
                self.run_state = ClockRunState::Paused;
                return Err(error);
            }
        };
        if let Some(motor) = &mut self.replay_motor {
            // An accepted clock sample remains part of monotonic continuity
            // even when the later operator control is rejected.
            motor.last = now;
        }
        let prior = if self.run_state == ClockRunState::Running
            && self.mode != eew_protocol::BackendMode::LiveShadow
            && !self.replay_work_pending
        {
            match self.advance_to(prepared.target_at(now)) {
                Ok(delta) => delta.or_else(|| Some(self.clock_delta())),
                Err(error) => {
                    self.run_state = ClockRunState::Paused;
                    return Err(error);
                }
            }
        } else {
            None
        };
        // One admitted monotonic sample supplies settlement and the later
        // control anchor. There is no fallible clock read after state mutation.
        prepared.anchor = now;
        Ok((prior, Some(prepared)))
    }

    pub(super) fn install_control_clock(&mut self, prepared: Option<ReplayMotor>) {
        if let Some(mut motor) = prepared {
            motor.position_ns = self.position_ns;
            motor.rate = self.rate;
            self.replay_motor = Some(motor);
        }
    }

    pub(super) fn prepare_worker_clock(&mut self) -> Result<Option<ReplayMotor>, BackendError> {
        let Some(mut motor) = self.replay_motor.clone() else {
            return Ok(None);
        };
        if let Err(error) = motor.rebase(self.position_ns, self.rate) {
            self.run_state = ClockRunState::Paused;
            return Err(error);
        }
        // Preserve accepted monotonic continuity even if a later adoption fails.
        if let Some(current) = self.replay_motor.as_mut() {
            current.last = motor.last;
        }
        Ok(Some(motor))
    }

    pub(super) fn rebase_replay(&mut self) -> Result<(), BackendError> {
        if let Some(motor) = &mut self.replay_motor
            && let Err(error) = motor.rebase(self.position_ns, self.rate)
        {
            self.run_state = ClockRunState::Paused;
            return Err(error);
        }
        Ok(())
    }

    pub(super) fn include_replay_cut(
        &mut self,
        prior: Option<Delta>,
        next: Option<Delta>,
    ) -> Option<Delta> {
        if self.pending_resnapshot {
            return None;
        }
        match (prior, next) {
            (Some(mut prior), Some(mut next)) => {
                next.previous_sequence = prior.previous_sequence;
                prior.changes.append(&mut next.changes);
                next.changes = prior.changes;
                if self.validate_delta_cut(&next).is_ok() {
                    Some(next)
                } else {
                    // Each cut has committed, but their composition can exceed
                    // the wire bounds. Publication already admitted the complete
                    // recoverable state, so return that same-epoch snapshot.
                    self.pending_resnapshot = true;
                    None
                }
            }
            (prior, None) => prior,
            (None, next) => next,
        }
    }
}
