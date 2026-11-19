//! Threshold comparisons used to assign the native P and S families.

use serde::Serialize;

/// The inclusive comparison used for a phase criterion.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Comparison {
    AtMost,
    AtLeast,
}

/// One threshold comparison as evaluated by the picker.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Criterion {
    /// JSON projects nonfinite measurements to null. The comparison result
    /// still reflects the original floating-point value.
    pub measured: f64,
    pub threshold: f64,
    pub comparison: Comparison,
    pub passed: bool,
}

impl Criterion {
    pub(crate) fn evaluate(measured: f64, threshold: f64, comparison: Comparison) -> Self {
        Self {
            measured,
            threshold,
            comparison,
            passed: match comparison {
                Comparison::AtMost => measured <= threshold,
                Comparison::AtLeast => measured >= threshold,
            },
        }
    }
}

/// The two checks that name a phase once the other evidence is sufficient.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct PhaseCriteria {
    pub horizontality: Criterion,
    pub horizontal_growth_ratio: Criterion,
}

impl PhaseCriteria {
    pub(crate) fn passed(&self) -> bool {
        self.horizontality.passed && self.horizontal_growth_ratio.passed
    }
}
