//! One completed count-detector window per configured regional count lane.

pub use eew_core::QualifiedCountUnavailableReason;
use eew_core::{
    HealthUseRecommendation, QualifiedCountAvailability, QualifiedCountDetectorInputFrameSummary,
};
use eew_domain::{MonotonicTimestamp, UtcTimestamp};
use eew_protocol::{LineageKind, LineageReference, OpaqueId, Sha256Hex};
use serde::{Deserialize, Serialize};

pub const SCHEMA: &str = "eew.product.regional-count-detector-windows/1";
pub const PRODUCT_ID: &str = "development.regional.count-detector-windows";
pub const DETAILS_SCHEMA: &str = "eew.product.regional-count-window-details/1";
pub const DETAILS_PRODUCT_ID: &str = "development.regional.count-window-details";
const MAX_EARLIER_REFUSALS: usize = 8;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Observation {
    pub capture_record_id: OpaqueId,
    pub capture_chunk_sha256: Sha256Hex,
    pub miniseed_sha256: Sha256Hex,
    pub transport_session: String,
    pub metadata_snapshot_sha256: Sha256Hex,
    pub metadata_epoch_sha256: Sha256Hex,
    pub configuration_sha256: Sha256Hex,
    pub receipt_monotonic: MonotonicTimestamp,
    pub detector_input_completed_monotonic: MonotonicTimestamp,
    pub start_utc: UtcTimestamp,
    pub end_exclusive_utc: UtcTimestamp,
    pub source_first_sample_index: u32,
    pub window_first_sample_index: u32,
    pub source_sample_count: u32,
    pub samples_offered: u32,
    pub warmup_samples: u32,
    pub opening_tests: u32,
}

impl Observation {
    #[must_use]
    pub fn capture_parent(&self) -> LineageReference {
        LineageReference {
            kind: LineageKind::CaptureSegment,
            id: self.capture_record_id.clone(),
            sha256: Some(self.capture_chunk_sha256),
        }
    }

    #[must_use]
    pub fn matches_channel(&self, channel: &super::view::Channel) -> bool {
        self.transport_session == channel.transport_session
            && self.receipt_monotonic <= channel.receipt_monotonic
            && Sha256Hex::parse(&channel.snapshot_sha256).ok()
                == Some(self.metadata_snapshot_sha256)
            && Sha256Hex::parse(&channel.epoch_sha256).ok() == Some(self.metadata_epoch_sha256)
    }

    pub(crate) fn valid(&self) -> bool {
        Sha256Hex::parse(self.capture_record_id.as_str()).is_ok()
            && !self.transport_session.is_empty()
            && self.transport_session.len() <= 1024
            && self.receipt_monotonic <= self.detector_input_completed_monotonic
            && self.start_utc < self.end_exclusive_utc
            && self.source_sample_count > 0
            && self
                .source_first_sample_index
                .checked_add(self.source_sample_count)
                .is_some()
            && self.samples_offered <= self.source_sample_count
            && self.warmup_samples <= self.samples_offered
            && self.opening_tests <= self.samples_offered
    }
}

/// The optional witness stays empty until a selected session completes a window.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Lane<T = Observation> {
    pub canonical_source: String,
    pub last_completed: Option<T>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Windows {
    pub schema_version: String,
    pub lanes: Vec<Lane>,
}

impl Windows {
    #[must_use]
    pub fn valid(&self) -> bool {
        self.schema_version == SCHEMA && valid_lanes(&self.lanes, Observation::valid)
    }

    #[must_use]
    pub fn capture_parents(&self) -> Vec<LineageReference> {
        self.lanes
            .iter()
            .filter_map(|lane| {
                lane.last_completed
                    .as_ref()
                    .map(Observation::capture_parent)
            })
            .collect()
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum Disposition {
    InputRefused {
        reason: QualifiedCountUnavailableReason,
    },
    HealthWithheld,
    FilterWarmup {
        samples_after_frame: usize,
        required_samples: usize,
    },
    Offered,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CompletedWindow {
    pub observation: Observation,
    pub disposition: Option<Disposition>,
}

impl CompletedWindow {
    pub(crate) fn for_frame(
        observation: Observation,
        frame: &QualifiedCountDetectorInputFrameSummary,
    ) -> Self {
        let disposition = match &frame.availability {
            QualifiedCountAvailability::Unavailable { reason } => Some(Disposition::InputRefused {
                reason: reason.clone(),
            }),
            QualifiedCountAvailability::Available
                if frame.health.detection_recommendation == HealthUseRecommendation::Exclude =>
            {
                Some(Disposition::HealthWithheld)
            }
            QualifiedCountAvailability::Available => frame.validity.and_then(|validity| {
                if validity.valid_from_sample_index.is_none() {
                    Some(Disposition::FilterWarmup {
                        samples_after_frame: validity.samples_after_frame,
                        required_samples: validity.required_warmup_samples,
                    })
                } else if observation.samples_offered > 0 {
                    Some(Disposition::Offered)
                } else {
                    None
                }
            }),
        };
        Self {
            observation,
            disposition,
        }
    }

    pub(crate) fn valid(&self) -> bool {
        self.observation.valid()
            && match &self.disposition {
                Some(Disposition::InputRefused { reason }) => {
                    self.observation.samples_offered == 0
                        && match reason {
                            QualifiedCountUnavailableReason::UnqualifiedHeaderProfile {
                                observed_sha256,
                            } => Sha256Hex::parse(observed_sha256).is_ok(),
                            _ => true,
                        }
                }
                Some(Disposition::HealthWithheld) => self.observation.samples_offered == 0,
                Some(Disposition::FilterWarmup {
                    samples_after_frame,
                    required_samples,
                }) => {
                    self.observation.samples_offered == 0 && samples_after_frame <= required_samples
                }
                Some(Disposition::Offered) => self.observation.samples_offered > 0,
                None => true,
            }
    }

    fn is_refusal(&self) -> bool {
        matches!(
            self.disposition,
            Some(Disposition::InputRefused { .. } | Disposition::HealthWithheld)
        )
    }
}

/// One processing update can finish several original slices before the next station cut.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CompletedBatch {
    pub latest: CompletedWindow,
    pub earlier_refusals: Vec<CompletedWindow>,
    pub earlier_refusals_truncated: bool,
}

impl CompletedBatch {
    #[must_use]
    pub fn from_windows<'a>(
        latest: CompletedWindow,
        earlier: impl DoubleEndedIterator<Item = &'a CompletedWindow>,
    ) -> Self {
        let mut earlier_refusals = Vec::new();
        let mut earlier_refusals_truncated = false;
        for window in earlier.rev().filter(|window| window.is_refusal()) {
            if earlier_refusals.len() == MAX_EARLIER_REFUSALS {
                earlier_refusals_truncated = true;
                break;
            }
            if same_basis(&window.observation, &latest.observation) {
                earlier_refusals.push(window.clone());
            } else {
                earlier_refusals_truncated = true;
            }
        }
        earlier_refusals.reverse();
        Self {
            latest,
            earlier_refusals,
            earlier_refusals_truncated,
        }
    }

    #[must_use]
    pub fn matches_channel(&self, channel: &super::view::Channel) -> bool {
        std::iter::once(&self.latest)
            .chain(&self.earlier_refusals)
            .all(|window| window.observation.matches_channel(channel))
    }

    pub(crate) fn valid(&self) -> bool {
        self.latest.valid()
            && self.earlier_refusals.len() <= MAX_EARLIER_REFUSALS
            && self.earlier_refusals.windows(2).all(|pair| {
                pair[0].observation.detector_input_completed_monotonic
                    <= pair[1].observation.detector_input_completed_monotonic
            })
            && self
                .earlier_refusals
                .iter()
                .enumerate()
                .all(|(index, window)| {
                    window.is_refusal()
                        && window.valid()
                        && same_basis(&window.observation, &self.latest.observation)
                        && !same_owned_slice(&window.observation, &self.latest.observation)
                        && window.observation.detector_input_completed_monotonic
                            <= self.latest.observation.detector_input_completed_monotonic
                        && self.earlier_refusals[..index].iter().all(|earlier| {
                            !same_owned_slice(&earlier.observation, &window.observation)
                        })
                })
    }
}

fn same_owned_slice(left: &Observation, right: &Observation) -> bool {
    left.capture_record_id == right.capture_record_id
        && left.source_first_sample_index == right.source_first_sample_index
        && left.source_sample_count == right.source_sample_count
}

fn same_basis(left: &Observation, right: &Observation) -> bool {
    left.transport_session == right.transport_session
        && left.metadata_snapshot_sha256 == right.metadata_snapshot_sha256
        && left.metadata_epoch_sha256 == right.metadata_epoch_sha256
        && left.configuration_sha256 == right.configuration_sha256
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Details {
    pub schema_version: String,
    pub lanes: Vec<Lane<CompletedBatch>>,
}

impl Details {
    #[must_use]
    pub fn valid(&self) -> bool {
        self.schema_version == DETAILS_SCHEMA && valid_lanes(&self.lanes, CompletedBatch::valid)
    }

    pub(crate) fn observations(&self) -> Windows {
        Windows {
            schema_version: SCHEMA.to_owned(),
            lanes: self
                .lanes
                .iter()
                .map(|lane| Lane {
                    canonical_source: lane.canonical_source.clone(),
                    last_completed: lane
                        .last_completed
                        .as_ref()
                        .map(|batch| batch.latest.observation.clone()),
                })
                .collect(),
        }
    }

    #[must_use]
    pub fn capture_parents(&self) -> Vec<LineageReference> {
        let mut parents = Vec::new();
        for batch in self
            .lanes
            .iter()
            .filter_map(|lane| lane.last_completed.as_ref())
        {
            for window in std::iter::once(&batch.latest).chain(&batch.earlier_refusals) {
                let parent = window.observation.capture_parent();
                if !parents.contains(&parent) {
                    parents.push(parent);
                }
            }
        }
        parents
    }
}

fn valid_lanes<T>(lanes: &[Lane<T>], valid: fn(&T) -> bool) -> bool {
    (1..=super::vertical_counts::SOURCES.len()).contains(&lanes.len())
        && lanes
            .windows(2)
            .all(|pair| pair[0].canonical_source < pair[1].canonical_source)
        && lanes.iter().all(|lane| {
            super::vertical_counts::SOURCES.contains(&lane.canonical_source.as_str())
                && lane.last_completed.as_ref().is_none_or(valid)
        })
}
