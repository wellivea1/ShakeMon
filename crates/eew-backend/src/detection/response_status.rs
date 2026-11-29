//! Bounded, value-free response outcomes from the original historical frames.

use eew_core::{CausalResponseCorrectionAvailability, DetectorInputFrame};
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, btree_map::Entry};

const MAX_COMPONENTS: usize = 32;
const MAX_REASONS_PER_COMPONENT: usize = 4;

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub(super) struct ResponseStatus {
    components: BTreeMap<String, Component>,
    omitted_component_windows: u64,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
struct Component {
    corrected_windows: u64,
    withheld_windows: u64,
    reasons: Vec<ReasonCount>,
    omitted_reason_windows: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
struct ReasonCount {
    native_reason: Value,
    windows: u64,
}

impl ResponseStatus {
    pub(super) fn observe(&mut self, frame: &DetectorInputFrame) {
        for channel in frame.response_correction().channels() {
            let status = channel.summary();
            self.record(&status.canonical_source, &status.availability);
        }
    }

    fn record(&mut self, channel: &str, availability: &CausalResponseCorrectionAvailability) {
        let capacity_reached = self.components.len() >= MAX_COMPONENTS;
        let component = match self.components.entry(channel.to_owned()) {
            Entry::Occupied(found) => found.into_mut(),
            Entry::Vacant(_) if capacity_reached => {
                self.omitted_component_windows += 1;
                return;
            }
            Entry::Vacant(vacant) => vacant.insert(Component::default()),
        };
        match availability {
            CausalResponseCorrectionAvailability::Available { .. } => {
                component.corrected_windows += 1
            }
            CausalResponseCorrectionAvailability::Unavailable { reason } => {
                component.withheld_windows += 1;
                let Ok(native_reason) = serde_json::to_value(reason) else {
                    component.omitted_reason_windows += 1;
                    return;
                };
                if let Some(seen) = component
                    .reasons
                    .iter_mut()
                    .find(|seen| seen.native_reason == native_reason)
                {
                    seen.windows += 1;
                } else if component.reasons.len() < MAX_REASONS_PER_COMPONENT {
                    component.reasons.push(ReasonCount {
                        native_reason,
                        windows: 1,
                    });
                } else {
                    component.omitted_reason_windows += 1;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eew_core::{BoundedResponseCorrectionRejection, ResponseCorrectionUnavailableReason};

    #[test]
    fn historical_response_keeps_native_nested_reasons_and_refuses_unbounded_detail()
    -> Result<(), serde_json::Error> {
        let rejected = CausalResponseCorrectionAvailability::Unavailable {
            reason: ResponseCorrectionUnavailableReason::BoundedFullResponseRejected {
                detail: BoundedResponseCorrectionRejection::NoRegisteredCandidate,
            },
        };
        let mut status = ResponseStatus::default();
        for _ in 0..2 {
            status.record("FDSN:XF_A__H_H_Z", &rejected);
        }
        for source in 1..=MAX_COMPONENTS {
            status.record(&format!("FDSN:XF_B{source}__H_H_Z"), &rejected);
        }
        for pole_count in 1..=MAX_REASONS_PER_COMPONENT {
            status.record(
                "FDSN:XF_A__H_H_Z",
                &CausalResponseCorrectionAvailability::Unavailable {
                    reason: ResponseCorrectionUnavailableReason::UnsupportedRootCardinality {
                        stage_number: 1,
                        zero_count: 2,
                        pole_count,
                    },
                },
            );
        }
        let output = serde_json::to_value(status)?;
        let status = &output["components"]["FDSN:XF_A__H_H_Z"];
        assert_eq!(status["withheld_windows"], 2 + MAX_REASONS_PER_COMPONENT);
        assert_eq!(status["reasons"][0]["windows"], 2);
        assert_eq!(
            status["reasons"][0]["native_reason"]["detail"]["rejection"],
            "no_registered_candidate"
        );
        assert_eq!(status["reasons"][1]["native_reason"]["pole_count"], 1);
        assert_eq!(status["omitted_reason_windows"], 1);
        assert_eq!(output["omitted_component_windows"], 1);
        Ok(())
    }
}
