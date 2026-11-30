//! Latest intake and completed count-detector diagnostics for regional count lanes.

pub use eew_core::QualifiedCountUnavailableReason;
use eew_core::{
    ComponentInputDisposition, ComponentInputObservation, HealthUseRecommendation,
    NormalizedWaveformRecord, QualifiedCountAvailability, QualifiedCountDetectorInputFrameSummary,
};
use eew_domain::{MonotonicTimestamp, UtcTimestamp};
use eew_protocol::{LineageKind, LineageReference, OpaqueId, Sha256Hex};
use serde::{Deserialize, Serialize};

pub const SCHEMA: &str = "eew.product.regional-count-detector-windows/2";
/// Released windows schema without detector startup progress. Readers keep it.
pub const SCHEMA_V1: &str = "eew.product.regional-count-detector-windows/1";
pub const PRODUCT_ID: &str = "development.regional.count-detector-windows";
pub const DETAILS_SCHEMA: &str = "eew.product.regional-count-window-details/2";
/// Released details schema without detector startup progress. Readers keep it.
pub const DETAILS_SCHEMA_V1: &str = "eew.product.regional-count-window-details/1";
pub const DETAILS_PRODUCT_ID: &str = "development.regional.count-window-details";
pub const INTAKE_SCHEMA: &str = "eew.product.regional-count-intake/1";
pub const INTAKE_PRODUCT_ID: &str = "development.regional.count-intake";
const MAX_EARLIER_REFUSALS: usize = 8;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ClosedPrefix {
    pub canonical_source: String,
    pub capture_record_id: OpaqueId,
    pub capture_chunk_sha256: Sha256Hex,
    pub capture_payload_sha256: Sha256Hex,
    pub miniseed_sha256: Sha256Hex,
    pub transport_session: String,
    pub metadata_snapshot_sha256: Sha256Hex,
    pub metadata_epoch_sha256: Sha256Hex,
    pub receipt_monotonic: MonotonicTimestamp,
    pub record_start_utc: UtcTimestamp,
    pub source_sample_count: u32,
    pub closed_prefix_samples: u32,
    pub finalized_through_start_utc: UtcTimestamp,
}

impl ClosedPrefix {
    /// The assembler owns the disposition. The verified input supplies custody.
    #[must_use]
    pub fn from_accepted_input(
        record: &NormalizedWaveformRecord,
        input: &ComponentInputObservation,
    ) -> Option<Self> {
        let capture = record.capture()?;
        let native = record.admitted_miniseed();
        let source = native.source().source().canonical();
        let prefix = input.closed_prefix.as_ref()?;
        if input.disposition != ComponentInputDisposition::AcceptedPending
            || input.capture_record_id != capture.record_id
            || input.canonical_source != source
            || input.record_start_utc != native.start_time_utc()
        {
            return None;
        }
        let metadata = record.metadata().epoch();
        let raw = record.raw_transport();
        let observation = Self {
            canonical_source: source.to_owned(),
            capture_record_id: OpaqueId::new("capture_record_id", &capture.record_id).ok()?,
            capture_chunk_sha256: Sha256Hex::parse(&capture.chunk_id).ok()?,
            capture_payload_sha256: Sha256Hex::parse(&capture.payload_sha256).ok()?,
            miniseed_sha256: Sha256Hex::from_content_hash(native.raw_sha256()),
            transport_session: raw.identity().session().as_str().to_owned(),
            metadata_snapshot_sha256: Sha256Hex::from_content_hash(metadata.snapshot_sha256()),
            metadata_epoch_sha256: Sha256Hex::from_content_hash(metadata.epoch_sha256()),
            receipt_monotonic: raw.arrival_monotonic(),
            record_start_utc: input.record_start_utc,
            source_sample_count: u32::try_from(record.original_samples().len()).ok()?,
            closed_prefix_samples: prefix.sample_count,
            finalized_through_start_utc: prefix.finalized_through_start_utc,
        };
        observation.valid().then_some(observation)
    }

    fn valid(&self) -> bool {
        super::vertical_counts::is_registered_source(&self.canonical_source)
            && Sha256Hex::parse(self.capture_record_id.as_str()).is_ok()
            && !self.transport_session.is_empty()
            && self.transport_session.len() <= 1024
            && (1..self.source_sample_count).contains(&self.closed_prefix_samples)
    }

    #[must_use]
    pub fn matches_channel(&self, channel: &super::view::Channel) -> bool {
        self.canonical_source == channel.canonical_source
            && self.capture_record_id.as_str() == channel.capture_record_id
            && self.transport_session == channel.transport_session
            && self.receipt_monotonic == channel.receipt_monotonic
            && self.record_start_utc == channel.sample_start_utc
            && self.finalized_through_start_utc < channel.sample_end_utc
            && Sha256Hex::parse(&channel.payload_sha256).ok() == Some(self.capture_payload_sha256)
            && Sha256Hex::parse(&channel.snapshot_sha256).ok()
                == Some(self.metadata_snapshot_sha256)
            && Sha256Hex::parse(&channel.epoch_sha256).ok() == Some(self.metadata_epoch_sha256)
    }

    #[must_use]
    pub fn capture_parent(&self) -> LineageReference {
        LineageReference {
            kind: LineageKind::CaptureSegment,
            id: self.capture_record_id.clone(),
            sha256: Some(self.capture_chunk_sha256),
        }
    }
}

/// Latest accepted intake for which a leading original slice was already closed.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Intake {
    pub schema_version: String,
    pub prefixes: Vec<ClosedPrefix>,
}

impl Intake {
    #[must_use]
    pub fn valid(&self) -> bool {
        self.schema_version == INTAKE_SCHEMA
            && self.prefixes.len() <= super::vertical_counts::MAX_REGISTERED_SOURCES
            && self.prefixes.iter().all(ClosedPrefix::valid)
            && self
                .prefixes
                .windows(2)
                .all(|pair| pair[0].canonical_source < pair[1].canonical_source)
    }

    #[must_use]
    pub fn capture_parents(&self) -> Vec<LineageReference> {
        self.prefixes
            .iter()
            .map(ClosedPrefix::capture_parent)
            .collect()
    }
}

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
    /// Detector samples since its last reset after this window (schema /2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detector_samples_since_reset: Option<u64>,
    /// Samples the detector needs after a reset before it tests for onsets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detector_startup_samples: Option<u64>,
    /// Largest STA/LTA ratio among this window's opening tests, in thousandths.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peak_tested_ratio_millis: Option<u64>,
    /// The detector's opening threshold, in thousandths (schema /2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opening_threshold_millis: Option<u64>,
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
            && self.detector_samples_since_reset.is_some()
                == self.detector_startup_samples.is_some()
            && self.opening_threshold_millis.is_some() == self.detector_startup_samples.is_some()
            && (self.peak_tested_ratio_millis.is_none() || self.opening_tests > 0)
    }

    /// Whether the observation carries any field introduced by schema /2.
    const fn has_progress(&self) -> bool {
        self.detector_samples_since_reset.is_some()
            || self.detector_startup_samples.is_some()
            || self.peak_tested_ratio_millis.is_some()
            || self.opening_threshold_millis.is_some()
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
        let without_progress = |observation: &Observation| {
            Observation::valid(observation) && !observation.has_progress()
        };
        match self.schema_version.as_str() {
            SCHEMA => valid_lanes(&self.lanes, Observation::valid),
            SCHEMA_V1 => valid_lanes(&self.lanes, without_progress),
            _ => false,
        }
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
    HealthWithheld {
        /// The research-only quiet hold kept the detector warm across this window.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        detector_held: bool,
    },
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
        detector_held: bool,
    ) -> Self {
        let disposition = match &frame.availability {
            QualifiedCountAvailability::Unavailable { reason } => Some(Disposition::InputRefused {
                reason: reason.clone(),
            }),
            QualifiedCountAvailability::Available
                if frame.health.detection_recommendation == HealthUseRecommendation::Exclude =>
            {
                Some(Disposition::HealthWithheld { detector_held })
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
                Some(Disposition::HealthWithheld { .. }) => self.observation.samples_offered == 0,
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
            Some(Disposition::InputRefused { .. } | Disposition::HealthWithheld { .. })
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
        let released_v1 = self.lanes.iter().all(|lane| {
            lane.last_completed.as_ref().is_none_or(|batch| {
                std::iter::once(&batch.latest)
                    .chain(&batch.earlier_refusals)
                    .all(|window| !window.observation.has_progress())
            })
        });
        match self.schema_version.as_str() {
            DETAILS_SCHEMA => valid_lanes(&self.lanes, CompletedBatch::valid),
            DETAILS_SCHEMA_V1 => released_v1 && valid_lanes(&self.lanes, CompletedBatch::valid),
            _ => false,
        }
    }

    /// The windows schema that accompanies this details schema in one cut.
    #[must_use]
    pub fn windows_schema(&self) -> &'static str {
        if self.schema_version == DETAILS_SCHEMA_V1 {
            SCHEMA_V1
        } else {
            SCHEMA
        }
    }

    pub(crate) fn observations(&self) -> Windows {
        Windows {
            schema_version: self.windows_schema().to_owned(),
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
    (1..=super::vertical_counts::MAX_REGISTERED_SOURCES).contains(&lanes.len())
        && lanes
            .windows(2)
            .all(|pair| pair[0].canonical_source < pair[1].canonical_source)
        && lanes.iter().all(|lane| {
            super::vertical_counts::is_registered_source(&lane.canonical_source)
                && lane.last_completed.as_ref().is_none_or(valid)
        })
}

#[cfg(test)]
mod tests {
    use super::{
        CompletedBatch, CompletedWindow, DETAILS_SCHEMA, DETAILS_SCHEMA_V1, Details, Disposition,
        Lane, Observation, SCHEMA, SCHEMA_V1, Windows,
    };
    use eew_domain::{MonotonicTimestamp, UtcTimestamp};
    use eew_protocol::{OpaqueId, Sha256Hex};

    fn observation(progress: (Option<u64>, Option<u64>)) -> Observation {
        let hash = Sha256Hex::parse(&"a".repeat(64)).unwrap();
        Observation {
            capture_record_id: OpaqueId::new("capture_record_id", "a".repeat(64)).unwrap(),
            capture_chunk_sha256: hash,
            miniseed_sha256: hash,
            transport_session: "session".to_owned(),
            metadata_snapshot_sha256: hash,
            metadata_epoch_sha256: hash,
            configuration_sha256: hash,
            receipt_monotonic: MonotonicTimestamp::from_nanos(1),
            detector_input_completed_monotonic: MonotonicTimestamp::from_nanos(2),
            start_utc: UtcTimestamp::from_unix_nanos(1_000).unwrap(),
            end_exclusive_utc: UtcTimestamp::from_unix_nanos(2_000).unwrap(),
            source_first_sample_index: 0,
            window_first_sample_index: 0,
            source_sample_count: 100,
            samples_offered: 100,
            warmup_samples: 0,
            opening_tests: 100,
            detector_samples_since_reset: progress.0,
            detector_startup_samples: progress.1,
            peak_tested_ratio_millis: None,
            opening_threshold_millis: progress.1.map(|_| 4_000),
        }
    }

    fn details(schema: &str, progress: (Option<u64>, Option<u64>)) -> Details {
        Details {
            schema_version: schema.to_owned(),
            lanes: vec![Lane {
                canonical_source: super::super::vertical_counts::SOURCES[0].to_owned(),
                last_completed: Some(CompletedBatch {
                    latest: CompletedWindow {
                        observation: observation(progress),
                        disposition: Some(Disposition::Offered),
                    },
                    earlier_refusals: Vec::new(),
                    earlier_refusals_truncated: false,
                }),
            }],
        }
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn released_v1_windows_still_read_and_v2_carries_detector_startup() {
        let none = (None, None);
        let both = (Some(482), Some(1_000));
        // A released /1 payload round-trips byte-for-byte and stays valid.
        let v1 = details(DETAILS_SCHEMA_V1, none);
        assert!(v1.valid());
        assert_eq!(v1.observations().schema_version, SCHEMA_V1);
        assert!(v1.observations().valid());
        let json = serde_json::to_string(&v1).unwrap();
        assert!(!json.contains("detector_samples_since_reset"));
        assert!(!json.contains("detector_startup_samples"));
        assert_eq!(serde_json::from_str::<Details>(&json).unwrap(), v1);
        // /1 cannot carry the /2 fields; /2 carries both or neither.
        assert!(!details(DETAILS_SCHEMA_V1, both).valid());
        assert!(details(DETAILS_SCHEMA, both).valid());
        assert!(details(DETAILS_SCHEMA, none).valid());
        assert!(!details(DETAILS_SCHEMA, (Some(482), None)).valid());
        // A detector configured without warmup reports zero startup samples.
        assert!(details(DETAILS_SCHEMA, (Some(0), Some(0))).valid());
        let v2 = details(DETAILS_SCHEMA, both);
        assert_eq!(v2.observations().schema_version, SCHEMA);
        assert!(v2.observations().valid());
        let windows = Windows {
            schema_version: SCHEMA_V1.to_owned(),
            lanes: v2.observations().lanes,
        };
        assert!(!windows.valid());
        assert!(!details("eew.product.regional-count-window-details/3", none).valid());
    }
}
