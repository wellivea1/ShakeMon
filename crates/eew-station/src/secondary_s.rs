//! Experimental secondary S proposals in a sustained vertical trigger.

use super::{
    Determination, EnergyRing, StationError, StationProcessorConfig, StationState, TimedCrossing,
    growth_ratio,
};
use eew_detect::{AmplitudeEvolution, CandidateDetector, Onset, Phase, s_pick};
use eew_domain::UtcTimestamp;

/// Independent proposal state. The primary detector and arrival history retain
/// their own state, including when a secondary proposal is refused.
#[derive(Clone, Debug, Default)]
pub(super) struct HeldTrigger {
    start_index: Option<u64>,
    gate_active: bool,
    last_proposal: Option<u64>,
    last_supported_onset: Option<u64>,
}

#[derive(Clone, Copy)]
pub(super) struct Proposal {
    boundary: u64,
    evolution: AmplitudeEvolution,
}

pub(super) struct Draft {
    pub(super) crossing: TimedCrossing,
    pub(super) onset_utc: UtcTimestamp,
    pub(super) determination: Determination,
}

impl HeldTrigger {
    pub(super) fn observe(
        &mut self,
        energy: &EnergyRing,
        context: (usize, usize),
        index: u64,
        held_and_eligible: bool,
        thresholds: &s_pick::Thresholds,
        one_second_samples: u64,
    ) -> Option<Proposal> {
        if !held_and_eligible {
            *self = Self::default();
            return None;
        }
        let start = *self.start_index.get_or_insert(index);
        let boundary = index.checked_sub(context.1 as u64)?;
        let first = boundary.checked_sub(context.0 as u64)?;
        if first < start {
            return None;
        }
        let (before_v, before_h, after_v, after_h) =
            energy.split_energy(boundary, (first, index))?;
        let evolution = AmplitudeEvolution {
            horizontal_growth: growth_ratio(before_h, after_h),
            vertical_growth: growth_ratio(before_v, after_v),
        };
        let eligible = evolution.horizontal_growth.is_finite()
            && evolution.horizontal_growth >= thresholds.minimum_amplitude_growth
            && evolution.horizontal_growth_ratio() >= thresholds.minimum_horizontal_growth_ratio;
        let enters_gate = eligible && !self.gate_active;
        self.gate_active = eligible;
        if !enters_gate
            || self
                .last_proposal
                .is_some_and(|previous| boundary - previous < one_second_samples)
        {
            return None;
        }
        self.last_proposal = Some(boundary);
        Some(Proposal {
            boundary,
            evolution,
        })
    }

    fn admit_onset(&mut self, onset: u64) -> bool {
        if self
            .last_supported_onset
            .is_some_and(|previous| onset <= previous)
        {
            return false;
        }
        self.last_supported_onset = Some(onset);
        true
    }
}

impl<D: CandidateDetector> StationState<D> {
    pub(super) fn assess_secondary_s(
        &mut self,
        proposal: Proposal,
        last_sample_utc: UtcTimestamp,
        config: &StationProcessorConfig,
    ) -> Result<Option<Draft>, StationError> {
        let boundary_utc = self.energy.time_at(proposal.boundary)?;
        let Some(episode) = self.history.filter(|history| {
            boundary_utc >= history.first_onset_utc
                && history.includes(boundary_utc, config.phase_history_window_nanos)
        }) else {
            return Ok(None);
        };
        let refinement = self
            .refinement
            .refine(&config.refinement, proposal.boundary);
        let s_pick::Outcome::S(support) = s_pick::assess(
            &config.s_thresholds,
            true,
            self.covariance.measure(),
            refinement,
            proposal.evolution,
        ) else {
            return Ok(None);
        };
        let onset_index = support.refinement.onset_index;
        if onset_index <= episode.previous_onset_index || !self.held_s.admit_onset(onset_index) {
            return Ok(None);
        }
        let onset_utc = self.energy.time_at(onset_index)?;
        let value = proposal.evolution.horizontal_growth;
        Ok(Some(Draft {
            crossing: TimedCrossing {
                onset: Onset {
                    first_crossing_index: proposal.boundary,
                    first_crossing_value: value,
                    peak_value: value,
                    threshold: config.s_thresholds.minimum_amplitude_growth,
                },
                phase: Phase::Triggered,
                latest_sample_utc: last_sample_utc,
                first_crossing_utc: boundary_utc,
                secondary_s: true,
            },
            onset_utc,
            determination: Determination::from_s(config, eew_detect::pick::PhaseFamily::S, support),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn post_context_and_a_fresh_hold_are_required() -> Result<(), Box<dyn std::error::Error>> {
        let mut gate = HeldTrigger::default();
        let mut energy = EnergyRing::new(76, 76);
        let thresholds = s_pick::Thresholds::unselected();
        for index in 0..126 {
            let utc = UtcTimestamp::from_unix_nanos(i64::try_from(index)? * 20_000_000)?;
            energy.push(index, utc, 1.0, if index < 50 { 1.0 } else { 16.0 });
            let proposal = gate.observe(&energy, (50, 25), index, true, &thresholds, 50);
            if index == 75 {
                assert_eq!(proposal.ok_or("expected proposal")?.boundary, 50);
            } else {
                assert!(proposal.is_none(), "unexpected proposal at sample {index}");
            }
        }

        // One ineligible sample terminates the hold even when the station's
        // underlying energy buffer still contains the old episode.
        assert!(
            gate.observe(&energy, (50, 25), 126, false, &thresholds, 50)
                .is_none()
        );
        for index in 127..203 {
            let utc = UtcTimestamp::from_unix_nanos(i64::try_from(index)? * 20_000_000)?;
            energy.push(index, utc, 1.0, 64.0);
            assert!(
                gate.observe(&energy, (50, 25), index, true, &thresholds, 50)
                    .is_none()
            );
        }
        Ok(())
    }
}
