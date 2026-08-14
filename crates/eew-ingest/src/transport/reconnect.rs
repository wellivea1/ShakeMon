use std::{collections::BTreeMap, time::Duration};

use seedlink_rs_protocol::SequenceNumber;

use crate::SeedLinkProtocol;

use super::{
    SeedLinkSessionConfig, SeedLinkStationKey, SeedLinkTransportError, config::ResumeScope,
};

const MAX_RECONNECT_ATTEMPTS: u32 = 1_000;
const MAX_RECONNECT_BACKOFF: Duration = Duration::from_secs(3_600);

/// Bounded deterministic reconnect policy.
///
/// Jitter belongs at an explicitly seeded orchestration layer; this state
/// machine itself is replay-stable.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReconnectPolicy {
    initial_backoff: Duration,
    maximum_backoff: Duration,
    maximum_attempts: u32,
}

impl ReconnectPolicy {
    /// Validates finite attempts and finite exponential-backoff bounds.
    pub fn new(
        initial_backoff: Duration,
        maximum_backoff: Duration,
        maximum_attempts: u32,
    ) -> Result<Self, SeedLinkTransportError> {
        if initial_backoff.is_zero() || initial_backoff > maximum_backoff {
            return Err(SeedLinkTransportError::invalid(
                "reconnect.initial_backoff",
                "must be non-zero and no greater than maximum_backoff",
            ));
        }
        if maximum_backoff > MAX_RECONNECT_BACKOFF {
            return Err(SeedLinkTransportError::invalid(
                "reconnect.maximum_backoff",
                format!("must not exceed {MAX_RECONNECT_BACKOFF:?}"),
            ));
        }
        if !(1..=MAX_RECONNECT_ATTEMPTS).contains(&maximum_attempts) {
            return Err(SeedLinkTransportError::invalid(
                "reconnect.maximum_attempts",
                format!("must be between 1 and {MAX_RECONNECT_ATTEMPTS}"),
            ));
        }
        Ok(Self {
            initial_backoff,
            maximum_backoff,
            maximum_attempts,
        })
    }

    /// Initial delay before retry one.
    #[must_use]
    pub const fn initial_backoff(self) -> Duration {
        self.initial_backoff
    }

    /// Capped delay.
    #[must_use]
    pub const fn maximum_backoff(self) -> Duration {
        self.maximum_backoff
    }

    /// Finite retry count.
    #[must_use]
    pub const fn maximum_attempts(self) -> u32 {
        self.maximum_attempts
    }
}

/// Observable outcome after one connection/session failure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReconnectDecision {
    /// Retry after a deterministic bounded delay.
    Retry {
        /// One-based attempt number.
        attempt: u32,
        /// Delay before the attempt.
        delay: Duration,
    },
    /// The configured finite retry budget is exhausted.
    Exhausted {
        /// Attempts already authorized.
        attempts: u32,
    },
}

/// Mutable reconnect attempt state, separate from transport I/O.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReconnectSchedule {
    policy: ReconnectPolicy,
    attempts: u32,
}

impl ReconnectSchedule {
    /// Starts an unused retry budget.
    #[must_use]
    pub const fn new(policy: ReconnectPolicy) -> Self {
        Self {
            policy,
            attempts: 0,
        }
    }

    /// Records another failure and returns the only authorized next action.
    pub fn after_failure(&mut self) -> ReconnectDecision {
        if self.attempts >= self.policy.maximum_attempts {
            return ReconnectDecision::Exhausted {
                attempts: self.attempts,
            };
        }
        self.attempts = self.attempts.saturating_add(1);
        let exponent = self.attempts.saturating_sub(1).min(31);
        let factor = 1_u32 << exponent;
        let delay = self
            .policy
            .initial_backoff
            .checked_mul(factor)
            .unwrap_or(self.policy.maximum_backoff)
            .min(self.policy.maximum_backoff);
        ReconnectDecision::Retry {
            attempt: self.attempts,
            delay,
        }
    }

    /// A session that durably captured a frame resets the consecutive-failure budget.
    pub fn record_success(&mut self) {
        self.attempts = 0;
    }

    /// Consecutive attempts authorized so far.
    #[must_use]
    pub const fn attempts(&self) -> u32 {
        self.attempts
    }
}

/// Per-configuration, per-station resume cursors.
///
/// The cursor is the last durably processed station sequence. SeedLink resumes
/// from that value and may repeat it; duplicate classification remains a
/// separate, explicit sequence-state concern.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResumeState {
    scope: ResumeScope,
    cursors: BTreeMap<SeedLinkStationKey, u64>,
}

impl ResumeState {
    /// Starts empty state scoped to the exact endpoint/protocol/subscriptions.
    #[must_use]
    pub fn new(config: &SeedLinkSessionConfig) -> Self {
        Self {
            scope: config.resume_scope(),
            cursors: BTreeMap::new(),
        }
    }

    /// Returns whether this state can be used for the exact active configuration.
    #[must_use]
    pub fn matches(&self, config: &SeedLinkSessionConfig) -> bool {
        self.scope == config.resume_scope()
    }

    /// Clears all cursors if any endpoint, security, protocol, station, or
    /// selector changed. Returns true when a reset occurred.
    pub fn synchronize_configuration(&mut self, config: &SeedLinkSessionConfig) -> bool {
        let scope = config.resume_scope();
        if self.scope == scope {
            return false;
        }
        self.scope = scope;
        self.cursors.clear();
        true
    }

    /// Sets the last durable cursor for one configured station.
    pub fn set_cursor(
        &mut self,
        config: &SeedLinkSessionConfig,
        key: &SeedLinkStationKey,
        sequence: u64,
    ) -> Result<(), SeedLinkTransportError> {
        if !self.matches(config) {
            return Err(SeedLinkTransportError::ResumeConfigurationMismatch);
        }
        if !config
            .subscriptions()
            .iter()
            .any(|subscription| subscription.key() == key)
        {
            return Err(SeedLinkTransportError::invalid(
                "resume.station",
                format!(
                    "station '{}_{}' is not configured",
                    key.network(),
                    key.station()
                ),
            ));
        }
        if config.protocol() == SeedLinkProtocol::V3 && sequence > SequenceNumber::V3_MAX {
            return Err(SeedLinkTransportError::invalid(
                "resume.sequence",
                format!(
                    "v3 cursor {sequence} exceeds six-hex-digit maximum {}",
                    SequenceNumber::V3_MAX
                ),
            ));
        }
        self.cursors.insert(key.clone(), sequence);
        Ok(())
    }

    /// Last durable cursor for a station.
    #[must_use]
    pub fn cursor(&self, key: &SeedLinkStationKey) -> Option<u64> {
        self.cursors.get(key).copied()
    }

    /// Number of station cursors retained.
    #[must_use]
    pub fn len(&self) -> usize {
        self.cursors.len()
    }

    /// Whether no station has a durable cursor.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.cursors.is_empty()
    }

    /// Explicitly discards every cursor without changing configuration scope.
    pub fn clear(&mut self) {
        self.cursors.clear();
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::time::Duration;

    use seedlink_rs_protocol::SequenceNumber;

    use crate::{
        FrameLimits, SeedLinkEndpoint, SeedLinkProtocol, SeedLinkStationSubscription,
        SeedLinkTransportSecurity,
    };

    use super::{
        ReconnectDecision, ReconnectPolicy, ReconnectSchedule, ResumeState, SeedLinkSessionConfig,
        SeedLinkStationKey,
    };

    fn config(protocol: SeedLinkProtocol, station: &str) -> SeedLinkSessionConfig {
        let endpoint =
            SeedLinkEndpoint::new("rtserve.test", 18_000, SeedLinkTransportSecurity::Plaintext)
                .expect("valid endpoint");
        let key = SeedLinkStationKey::new("FR", station).expect("valid station");
        let subscription = SeedLinkStationSubscription::new(key, vec!["00_HH?.D".to_owned()])
            .expect("valid subscription");
        SeedLinkSessionConfig::new(
            endpoint,
            protocol,
            vec![subscription],
            (protocol == SeedLinkProtocol::V4).then(|| "eew-test/1".to_owned()),
            Duration::from_secs(2),
            Duration::from_secs(2),
            FrameLimits::conservative(),
        )
        .expect("valid config")
    }

    #[test]
    fn reconnect_backoff_caps_and_exhausts() {
        let policy =
            ReconnectPolicy::new(Duration::from_millis(100), Duration::from_millis(250), 4)
                .expect("valid policy");
        let mut schedule = ReconnectSchedule::new(policy);
        assert_eq!(
            schedule.after_failure(),
            ReconnectDecision::Retry {
                attempt: 1,
                delay: Duration::from_millis(100)
            }
        );
        assert_eq!(
            schedule.after_failure(),
            ReconnectDecision::Retry {
                attempt: 2,
                delay: Duration::from_millis(200)
            }
        );
        assert_eq!(
            schedule.after_failure(),
            ReconnectDecision::Retry {
                attempt: 3,
                delay: Duration::from_millis(250)
            }
        );
        assert_eq!(
            schedule.after_failure(),
            ReconnectDecision::Retry {
                attempt: 4,
                delay: Duration::from_millis(250)
            }
        );
        assert_eq!(
            schedule.after_failure(),
            ReconnectDecision::Exhausted { attempts: 4 }
        );
    }

    #[test]
    fn reconnect_success_resets_attempts() {
        let policy = ReconnectPolicy::new(Duration::from_secs(1), Duration::from_secs(4), 2)
            .expect("valid policy");
        let mut schedule = ReconnectSchedule::new(policy);
        let _decision = schedule.after_failure();
        assert_eq!(schedule.attempts(), 1);
        schedule.record_success();
        assert_eq!(schedule.attempts(), 0);
        assert!(matches!(
            schedule.after_failure(),
            ReconnectDecision::Retry { attempt: 1, .. }
        ));
    }

    #[test]
    fn reconnect_policy_is_always_finite() {
        assert!(ReconnectPolicy::new(Duration::from_secs(1), Duration::from_secs(2), 0).is_err());
        assert!(ReconnectPolicy::new(Duration::from_secs(3), Duration::from_secs(2), 1).is_err());
    }

    #[test]
    fn resume_is_per_station_and_configuration() {
        let first_config = config(SeedLinkProtocol::V3, "RUSF");
        let key = first_config.subscriptions()[0].key().clone();
        let mut state = ResumeState::new(&first_config);
        state
            .set_cursor(&first_config, &key, 0x12_3456)
            .expect("valid cursor");
        assert_eq!(state.cursor(&key), Some(0x12_3456));
        assert_eq!(state.len(), 1);
        assert!(!state.synchronize_configuration(&first_config));

        let changed = config(SeedLinkProtocol::V3, "OGSI");
        assert!(state.synchronize_configuration(&changed));
        assert!(state.is_empty());
        assert!(state.matches(&changed));
    }

    #[test]
    fn v3_resume_rejects_values_not_renderable_in_six_hex_digits() {
        let config = config(SeedLinkProtocol::V3, "RUSF");
        let key = config.subscriptions()[0].key().clone();
        let mut state = ResumeState::new(&config);
        assert!(
            state
                .set_cursor(&config, &key, SequenceNumber::V3_MAX + 1)
                .is_err()
        );
    }

    #[test]
    fn state_from_another_configuration_fails_closed() {
        let first = config(SeedLinkProtocol::V3, "RUSF");
        let second = config(SeedLinkProtocol::V4, "RUSF");
        let key = second.subscriptions()[0].key().clone();
        let mut state = ResumeState::new(&first);
        assert!(state.set_cursor(&second, &key, 1).is_err());
    }
}
