//! Independent count-domain candidate processing for the two qualified development streams.

use std::sync::Arc;

use eew_core::{
    AssembledComponentWindow, Clock, ComponentAssembler, ComponentGroupKey,
    ComponentInputObservation, ComponentReleasePolicy, NormalizedWaveformRecord,
    QUALIFIED_COUNT_PASC_SOURCE, QualifiedCountDetectorInputAnalyzer,
    QualifiedCountDetectorInputConfig, QualifiedCountDetectorInputFrameSummary,
    QualifiedCountInitialization, WaveformHealthAnalyzer,
};
use eew_detect::recursive_sta_lta::{Config, Detector};
use eew_domain::UtcTimestamp;
use eew_protocol::{
    OpaqueId, ProducerIdentity, ProductEnvelope, ProtocolTimestamp, Revision, Sha256Hex,
};
use eew_station::{
    QualifiedCountDetectorDiagnostics, QualifiedCountStationError, QualifiedCountStationProcessor,
    QualifiedCountStationProcessorConfig,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const SOURCES: [&str; 2] = [QUALIFIED_COUNT_PASC_SOURCE, "FDSN:CI_GSC__H_N_Z"];
/// Further 100 Hz verticals whose retained records pass the same qualified
/// header profiles. Selectable only by explicit development configuration
/// (proposed ADR-0113); they are outside the frozen EXP-0018 population.
pub const DEVELOPMENT_ADDITIONAL_SOURCES: [&str; 4] = [
    "FDSN:CI_DJJ__H_H_Z",
    "FDSN:CI_GR2__H_H_Z",
    "FDSN:CI_SPF__H_H_Z",
    "FDSN:CI_WSS__H_H_Z",
];
/// The most count lanes one regional selection can register.
pub const MAX_REGISTERED_SOURCES: usize = SOURCES.len() + DEVELOPMENT_ADDITIONAL_SOURCES.len();

/// Whether a canonical source is a registered regional count vertical.
#[must_use]
pub fn is_registered_source(source: &str) -> bool {
    SOURCES.contains(&source) || DEVELOPMENT_ADDITIONAL_SOURCES.contains(&source)
}

type Counter = QualifiedCountStationProcessor<
    Detector,
    fn(f64) -> Result<Detector, QualifiedCountStationError>,
>;

fn detector(rate: f64) -> Result<Detector, QualifiedCountStationError> {
    Detector::new(Config::unselected(), rate).map_err(|e| {
        QualifiedCountStationError::UnusableDetector {
            rate_hz: rate,
            detail: e.to_string(),
        }
    })
}
/// The opening threshold of the unselected detector every count lane builds.
fn opening_threshold() -> f64 {
    Config::unselected().thresholds.trigger
}

/// A finite, non-negative ratio in rounded thousandths for display products.
fn thousandths(value: f64) -> Option<u64> {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the value is checked finite, non-negative and in range first"
    )]
    (value.is_finite() && (0.0..1.0e15).contains(&value)).then(|| (value * 1000.0).round() as u64)
}

fn fail(error: impl std::fmt::Display) -> crate::BackendError {
    super::failed(error.to_string())
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CountRelease {
    #[default]
    Deadline,
    CompleteChannelOrDeadline,
    PrecisionAlignedChannelOrDeadline,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CountAssembly {
    pub release: CountRelease,
    pub maximum_wait_nanos: u64,
}

impl Default for CountAssembly {
    fn default() -> Self {
        Self {
            release: CountRelease::Deadline,
            maximum_wait_nanos: eew_core::DEFAULT_COMPONENT_REORDER_WINDOW_NANOS,
        }
    }
}

impl CountAssembly {
    pub fn validate_recorded(self) -> Result<(), crate::BackendError> {
        if self.release == CountRelease::PrecisionAlignedChannelOrDeadline {
            return Err(fail(
                "precision-aligned vertical count release requires verified regional working-state ingress",
            ));
        }
        eew_core::ComponentAssemblyConfig::default()
            .with_reorder_window_nanos(self.maximum_wait_nanos)
            .map_err(fail)?;
        Ok(())
    }

    pub fn validate_verified_regional(self) -> Result<(), crate::BackendError> {
        let ceiling = match self.release {
            CountRelease::Deadline => eew_core::MAX_COMPONENT_REORDER_WINDOW_NANOS,
            CountRelease::CompleteChannelOrDeadline
            | CountRelease::PrecisionAlignedChannelOrDeadline => {
                ComponentAssembler::MAX_SINGLE_CHANNEL_COVERAGE_WAIT_NANOS
            }
        };
        if self.maximum_wait_nanos > ceiling {
            return Err(fail(format!(
                "regional vertical count wait exceeds the configured ceiling of {ceiling} ns"
            )));
        }
        Ok(())
    }
}

#[derive(Serialize)]
pub struct WindowRelease {
    pub window_index: i64,
    pub window_start_utc: UtcTimestamp,
    pub first_observed_at: eew_domain::MonotonicTimestamp,
    pub deadline: Option<eew_domain::MonotonicTimestamp>,
    pub emission_reason: eew_core::ComponentEmissionReason,
}

#[derive(Serialize)]
pub struct Frame {
    pub input: QualifiedCountDetectorInputFrameSummary,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_release: Option<WindowRelease>,
    pub valid_samples_offered: u64,
    pub diagnostics: QualifiedCountDetectorDiagnostics,
    pub candidates: Vec<ProductEnvelope>,
    pub detector_resets: Vec<eew_station::QualifiedCountStationResetReason>,
    /// The research-only hold kept a Quiet detector across this spike-excluded frame.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub detector_held_quiet: bool,
    #[serde(skip)]
    pub count_window: Option<super::count_window::CompletedWindow>,
}

#[derive(Default)]
pub struct Update {
    pub observation: Option<ComponentInputObservation>,
    pub withheld_before: Option<UtcTimestamp>,
    pub frames: Vec<Frame>,
}

pub struct Station {
    vertical: &'static str,
    producer: ProducerIdentity,
    selection: Option<CountAssembly>,
    regional: bool,
    verified_handoffs: bool,
    pasc_correction_continuity: bool,
    quiet_hold: bool,
    assembler: ComponentAssembler,
    health: WaveformHealthAnalyzer,
    input: QualifiedCountDetectorInputAnalyzer,
    detector: Counter,
    current: Option<(ComponentGroupKey, UtcTimestamp)>,
    last_closed: Option<UtcTimestamp>,
    replacement_floor: Option<UtcTimestamp>,
}

impl Station {
    pub fn new(
        vertical: &'static str,
        producer: ProducerIdentity,
    ) -> Result<Self, crate::BackendError> {
        Self::build(vertical, producer, None, false, false, false, false)
    }

    pub fn with_assembly(
        vertical: &'static str,
        producer: ProducerIdentity,
        selection: CountAssembly,
    ) -> Result<Self, crate::BackendError> {
        selection.validate_recorded()?;
        Self::build(
            vertical,
            producer,
            Some(selection),
            false,
            false,
            false,
            false,
        )
    }

    pub fn with_verified_regional_assembly(
        vertical: &'static str,
        producer: ProducerIdentity,
        selection: CountAssembly,
    ) -> Result<Self, crate::BackendError> {
        selection.validate_verified_regional()?;
        Self::build(
            vertical,
            producer,
            Some(selection),
            true,
            false,
            false,
            false,
        )
    }

    pub fn with_verified_regional_handoff_assembly(
        vertical: &'static str,
        producer: ProducerIdentity,
        selection: CountAssembly,
    ) -> Result<Self, crate::BackendError> {
        selection.validate_verified_regional()?;
        Self::build(
            vertical,
            producer,
            Some(selection),
            true,
            true,
            false,
            false,
        )
    }

    /// Explicit proposed PASC representation for the capture-verified regional lane.
    pub fn with_verified_regional_pasc_correction_assembly(
        producer: ProducerIdentity,
        selection: CountAssembly,
        verified_handoffs: bool,
    ) -> Result<Self, crate::BackendError> {
        selection.validate_verified_regional()?;
        Self::build(
            QUALIFIED_COUNT_PASC_SOURCE,
            producer,
            Some(selection),
            true,
            verified_handoffs,
            true,
            false,
        )
    }

    /// Research-only: hold a Quiet detector across confirmed short-spike
    /// exclusions on this verified regional lane. The unselected thresholds and
    /// every other reset stay unchanged; the lane receives its own identities.
    pub fn with_quiet_hold_across_spike_exclusion(self) -> Result<Self, crate::BackendError> {
        if !self.regional {
            return Err(fail("quiet hold requires the verified regional count lane"));
        }
        Self::build(
            self.vertical,
            self.producer,
            self.selection,
            self.regional,
            self.verified_handoffs,
            self.pasc_correction_continuity,
            true,
        )
    }

    fn build(
        vertical: &'static str,
        mut producer: ProducerIdentity,
        selection: Option<CountAssembly>,
        regional: bool,
        verified_handoffs: bool,
        pasc_correction_continuity: bool,
        quiet_hold: bool,
    ) -> Result<Self, crate::BackendError> {
        let configured = selection.unwrap_or_default();
        if !is_registered_source(vertical) {
            return Err(fail("unregistered count source"));
        }
        let base = super::development_input_config()?;
        let cfg = QualifiedCountDetectorInputConfig::new(8, 1024)
            .map_err(fail)?
            .with_initialization(QualifiedCountInitialization::FirstSampleAnchor)
            .with_development_profile97();
        let station = QualifiedCountStationProcessorConfig::new(8)
            .map_err(fail)?
            .with_initialization(QualifiedCountInitialization::FirstSampleAnchor)
            .with_development_profile97();
        let (cfg, station) = if verified_handoffs {
            (
                cfg.with_verified_regional_handoffs(),
                station.with_verified_regional_handoffs(),
            )
        } else {
            (cfg, station)
        };
        let (cfg, station) = if pasc_correction_continuity {
            (
                cfg.with_pasc_correction_continuity(),
                station.with_pasc_correction_continuity(),
            )
        } else {
            (cfg, station)
        };
        let station = if quiet_hold {
            station.with_quiet_hold_across_spike_exclusion()
        } else {
            station
        };
        let precision_aligned =
            configured.release == CountRelease::PrecisionAlignedChannelOrDeadline;
        let extended_wait = (precision_aligned
            || (regional
                && configured.release == CountRelease::CompleteChannelOrDeadline
                && configured.maximum_wait_nanos > eew_core::MAX_COMPONENT_REORDER_WINDOW_NANOS))
            .then_some(configured.maximum_wait_nanos);
        let assembly = if extended_wait.is_some() {
            base.component_assembly()
        } else {
            base.component_assembly()
                .with_reorder_window_nanos(configured.maximum_wait_nanos)
                .map_err(fail)?
        };
        let release = match configured.release {
            CountRelease::Deadline => ComponentReleasePolicy::Deadline,
            CountRelease::CompleteChannelOrDeadline
            | CountRelease::PrecisionAlignedChannelOrDeadline => {
                ComponentReleasePolicy::CompleteChannelOrDeadline {
                    canonical_source: vertical.to_owned(),
                }
            }
        };
        let (component, identity) = if quiet_hold {
            let identity = match (regional, pasc_correction_continuity, verified_handoffs) {
                (true, true, true) => "eew-backend/verified-regional-qualified-vertical/10",
                (true, true, false) => "eew-backend/verified-regional-qualified-vertical/9",
                (true, false, true) => "eew-backend/verified-regional-qualified-vertical/8",
                (true, false, false) => "eew-backend/verified-regional-qualified-vertical/7",
                (false, ..) => {
                    return Err(fail("quiet hold requires the verified regional count lane"));
                }
            };
            ("eew-backend/verified-regional-qualified-vertical", identity)
        } else if pasc_correction_continuity && verified_handoffs {
            (
                "eew-backend/verified-regional-qualified-vertical",
                "eew-backend/verified-regional-qualified-vertical/6",
            )
        } else if pasc_correction_continuity {
            (
                "eew-backend/verified-regional-qualified-vertical",
                "eew-backend/verified-regional-qualified-vertical/5",
            )
        } else if verified_handoffs {
            (
                "eew-backend/verified-regional-qualified-vertical",
                "eew-backend/verified-regional-qualified-vertical/4",
            )
        } else if regional {
            (
                "eew-backend/verified-regional-qualified-vertical",
                "eew-backend/verified-regional-qualified-vertical/3",
            )
        } else {
            (
                "eew-backend/recorded-qualified-vertical",
                "eew-backend/recorded-qualified-vertical/1",
            )
        };
        let basis = (
            identity,
            SOURCES,
            assembly,
            &release,
            base.waveform_health(),
            cfg,
            station,
            Config::unselected(),
        );
        let bytes = match extended_wait {
            Some(wait) if precision_aligned => {
                serde_json::to_vec(&("regional-precision-aligned-count-window/1", basis, wait))
            }
            Some(wait) => serde_json::to_vec(&("regional-extended-count-window/1", basis, wait)),
            None => serde_json::to_vec(&basis),
        }
        .map_err(fail)?;
        // Additional development verticals carry their own registration basis,
        // so PASC and GSC keep their original configuration identities.
        let bytes = if DEVELOPMENT_ADDITIONAL_SOURCES.contains(&vertical) {
            let mut tagged = serde_json::to_vec(&(
                "development-additional-qualified-vertical/1",
                DEVELOPMENT_ADDITIONAL_SOURCES,
            ))
            .map_err(fail)?;
            tagged.extend_from_slice(&bytes);
            tagged
        } else {
            bytes
        };
        let assembler = match extended_wait {
            Some(wait) if precision_aligned => {
                ComponentAssembler::with_precision_aligned_single_channel_coverage_wait(
                    assembly,
                    vertical.to_owned(),
                    wait,
                )
                .map_err(fail)?
            }
            Some(wait) => ComponentAssembler::with_single_channel_coverage_wait(
                assembly,
                vertical.to_owned(),
                wait,
            )
            .map_err(fail)?,
            None => ComponentAssembler::with_release_policy(assembly, release),
        };
        producer.component = component.to_owned();
        producer.configuration_sha256 =
            Sha256Hex::parse(&format!("{:x}", Sha256::digest(bytes))).map_err(fail)?;
        let health = if regional {
            WaveformHealthAnalyzer::with_retained_sample_spike_ownership(base.waveform_health())
        } else {
            WaveformHealthAnalyzer::new(base.waveform_health())
        };
        Ok(Self {
            vertical,
            producer,
            selection,
            regional,
            verified_handoffs,
            pasc_correction_continuity,
            quiet_hold,
            assembler,
            health,
            input: QualifiedCountDetectorInputAnalyzer::new(cfg),
            detector: QualifiedCountStationProcessor::new(station, detector),
            current: None,
            last_closed: None,
            replacement_floor: None,
        })
    }

    pub fn configuration_sha256(&self) -> String {
        self.producer.configuration_sha256.to_hex()
    }

    pub fn replacement_floor(&self) -> Option<UtcTimestamp> {
        self.replacement_floor
    }

    /// Preserve same-delivery closed progress across loss. A proven cold
    /// replacement also withholds packets overlapping the prior physical cut.
    pub fn reset(&mut self, replacement: bool) -> Result<usize, crate::BackendError> {
        let discarded = self
            .assembler
            .reset_preserving_closed_progress()
            .map_err(fail)?;
        let mut fresh = Self::build(
            self.vertical,
            self.producer.clone(),
            self.selection,
            self.regional,
            self.verified_handoffs,
            self.pasc_correction_continuity,
            self.quiet_hold,
        )?;
        if !replacement {
            std::mem::swap(&mut self.assembler, &mut fresh.assembler);
        }
        fresh.last_closed = self.last_closed;
        fresh.replacement_floor = if replacement {
            self.last_closed
        } else {
            self.replacement_floor
        };
        *self = fresh;
        Ok(discarded)
    }

    pub fn ingest(
        &mut self,
        record: &Arc<NormalizedWaveformRecord>,
        clock: &dyn Clock,
    ) -> Result<Update, crate::BackendError> {
        if record.capture().is_none() {
            return Err(fail(
                "qualified count input requires its original capture receipt",
            ));
        }
        let mini = record.admitted_miniseed();
        if mini.source().source().canonical() != self.vertical {
            return self.advance(clock, false);
        }
        if let Some(floor) = self.replacement_floor
            && mini.start_time_utc() < floor
        {
            let mut update = self.advance(clock, false)?;
            update.withheld_before = Some(floor);
            return Ok(update);
        }
        let admitted = self
            .assembler
            .ingest(record, clock.now()?.monotonic)
            .map_err(fail)?;
        let obs = admitted.observation().clone();
        if matches!(
            obs.disposition,
            eew_core::ComponentInputDisposition::AcceptedPending
        ) && self
            .current
            .as_ref()
            .is_none_or(|(_, end)| mini.expected_next_sample_time_utc() >= *end)
        {
            self.current = Some((
                ComponentGroupKey::for_record(record).map_err(fail)?,
                mini.expected_next_sample_time_utc(),
            ));
        }
        let mut update = self.observe(admitted.into_emitted(), clock)?;
        update.observation = Some(obs);
        Ok(update)
    }

    pub fn advance(
        &mut self,
        clock: &dyn Clock,
        finish: bool,
    ) -> Result<Update, crate::BackendError> {
        let windows = if finish {
            self.assembler.finish()
        } else {
            self.assembler.advance_to(clock.now()?.monotonic)
        }
        .map_err(fail)?;
        self.observe(windows, clock)
    }

    fn count_window(
        &self,
        window: &AssembledComponentWindow,
        frame: &QualifiedCountDetectorInputFrameSummary,
        offered: u64,
        diagnostics: &QualifiedCountDetectorDiagnostics,
        detector_held: bool,
        progress: Option<eew_station::QualifiedCountDetectorProgress>,
    ) -> Option<super::count_window::CompletedWindow> {
        let ownership = &frame.source_ownership;
        let record = window
            .slices()
            .iter()
            .map(|slice| slice.record())
            .find(|record| {
                record.input_record_id() == ownership.capture_record_id
                    && record.admitted_miniseed().source().source().canonical() == self.vertical
                    && record.admitted_miniseed().raw_sha256().to_hex()
                        == ownership.raw_record_sha256
            })?;
        let capture = record.capture()?;
        let epoch = record.metadata().epoch();
        let raw = record.raw_transport();
        let observation = super::count_window::Observation {
            capture_record_id: OpaqueId::new("capture_record_id", &capture.record_id).ok()?,
            capture_chunk_sha256: Sha256Hex::parse(&capture.chunk_id).ok()?,
            miniseed_sha256: Sha256Hex::from_content_hash(record.admitted_miniseed().raw_sha256()),
            transport_session: raw.identity().session().as_str().to_owned(),
            metadata_snapshot_sha256: Sha256Hex::from_content_hash(epoch.snapshot_sha256()),
            metadata_epoch_sha256: Sha256Hex::from_content_hash(epoch.epoch_sha256()),
            configuration_sha256: self.producer.configuration_sha256,
            receipt_monotonic: raw.arrival_monotonic(),
            detector_input_completed_monotonic: frame.processing_completed_at_monotonic,
            start_utc: frame.output_start_utc,
            end_exclusive_utc: frame.output_end_exclusive_utc,
            source_first_sample_index: ownership.source_first_index,
            window_first_sample_index: ownership.window_first_index,
            source_sample_count: ownership.sample_count,
            samples_offered: u32::try_from(offered).ok()?,
            warmup_samples: u32::try_from(diagnostics.warmup_samples_after_step).ok()?,
            opening_tests: u32::try_from(diagnostics.opening_threshold_tests).ok()?,
            detector_samples_since_reset: progress.map(|progress| progress.samples_since_reset),
            detector_startup_samples: progress.map(|progress| progress.startup_samples),
            peak_tested_ratio_millis: diagnostics.peak_tested_ratio.and_then(thousandths),
            opening_threshold_millis: progress.and_then(|_| thousandths(opening_threshold())),
        };
        Some(super::count_window::CompletedWindow::for_frame(
            observation,
            frame,
            detector_held,
        ))
    }

    fn observe(
        &mut self,
        windows: Vec<AssembledComponentWindow>,
        clock: &dyn Clock,
    ) -> Result<Update, crate::BackendError> {
        let mut update = Update::default();
        for window in windows {
            let end = window
                .summary()
                .window_timing_basis
                .window_end_exclusive_utc;
            self.last_closed = Some(self.last_closed.map_or(end, |old| old.max(end)));
            let assessed = self.health.assess_window(&window).map_err(fail)?;
            for frame in self
                .input
                .process_window(&window, &assessed, clock)
                .map_err(fail)?
            {
                let before = self.detector.statistics().valid_samples_observed;
                let (outcome, diagnostics) = self
                    .detector
                    .observe_with_diagnostics(&frame, clock)
                    .map_err(fail)?;
                let candidates = outcome
                    .candidates()
                    .iter()
                    .map(|c| {
                        eew_station::envelope::candidate_envelope(
                            &self.producer,
                            ProtocolTimestamp::from_utc(c.created_at_utc),
                            Revision::FIRST,
                            c,
                        )
                    })
                    .collect::<Result<_, _>>()
                    .map_err(fail)?;
                let valid_samples_offered =
                    self.detector.statistics().valid_samples_observed - before;
                let count_window = if self.regional {
                    self.count_window(
                        &window,
                        frame.summary(),
                        valid_samples_offered,
                        &diagnostics,
                        outcome.held_quiet_detector(),
                        diagnostics.detector_progress,
                    )
                } else {
                    None
                };
                update.frames.push(Frame {
                    input: frame.summary().clone(),
                    window_release: self.selection.map(|_| {
                        let summary = window.summary();
                        WindowRelease {
                            window_index: summary.window_timing_basis.window_index,
                            window_start_utc: summary.window_timing_basis.window_start_utc,
                            first_observed_at: summary.first_observed_at,
                            deadline: summary.deadline,
                            emission_reason: summary.emission_reason,
                        }
                    }),
                    valid_samples_offered,
                    diagnostics,
                    candidates,
                    detector_resets: outcome.resets().to_vec(),
                    detector_held_quiet: outcome.held_quiet_detector(),
                    count_window,
                });
            }
        }
        if let Some((current, _)) = &self.current {
            self.assembler
                .retire_superseded_metadata(current)
                .map_err(fail)?;
        }
        Ok(update)
    }
}
