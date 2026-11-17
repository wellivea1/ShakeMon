//! Independent count-domain candidate processing for the two qualified development streams.

use std::sync::Arc;

use eew_core::{
    AssembledComponentWindow, Clock, ComponentAssembler, ComponentGroupKey,
    ComponentInputObservation, ComponentReleasePolicy, NormalizedWaveformRecord,
    QualifiedCountDetectorInputAnalyzer, QualifiedCountDetectorInputConfig,
    QualifiedCountDetectorInputFrameSummary, QualifiedCountInitialization, WaveformHealthAnalyzer,
};
use eew_detect::recursive_sta_lta::{Config, Detector};
use eew_domain::UtcTimestamp;
use eew_protocol::{ProducerIdentity, ProductEnvelope, ProtocolTimestamp, Revision, Sha256Hex};
use eew_station::{
    QualifiedCountDetectorDiagnostics, QualifiedCountStationError, QualifiedCountStationProcessor,
    QualifiedCountStationProcessorConfig,
};
use serde::Serialize;
use sha2::{Digest, Sha256};

pub const SOURCES: [&str; 2] = ["FDSN:CI_PASC_00_H_H_Z", "FDSN:CI_GSC__H_N_Z"];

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
fn fail(error: impl std::fmt::Display) -> crate::BackendError {
    super::failed(error.to_string())
}

#[derive(Serialize)]
pub struct Frame {
    pub input: QualifiedCountDetectorInputFrameSummary,
    pub valid_samples_offered: u64,
    pub diagnostics: QualifiedCountDetectorDiagnostics,
    pub candidates: Vec<ProductEnvelope>,
    pub detector_resets: Vec<eew_station::QualifiedCountStationResetReason>,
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
        mut producer: ProducerIdentity,
    ) -> Result<Self, crate::BackendError> {
        if !SOURCES.contains(&vertical) {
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
        let bytes = serde_json::to_vec(&(
            "eew-backend/recorded-qualified-vertical/1",
            SOURCES,
            base.component_assembly(),
            ComponentReleasePolicy::Deadline,
            base.waveform_health(),
            cfg,
            station,
            Config::unselected(),
        ))
        .map_err(fail)?;
        producer.component = "eew-backend/recorded-qualified-vertical".to_owned();
        producer.configuration_sha256 =
            Sha256Hex::parse(&format!("{:x}", Sha256::digest(bytes))).map_err(fail)?;
        Ok(Self {
            vertical,
            producer,
            assembler: ComponentAssembler::with_release_policy(
                base.component_assembly(),
                ComponentReleasePolicy::Deadline,
            ),
            health: WaveformHealthAnalyzer::new(base.waveform_health()),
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
        let mut fresh = Self::new(self.vertical, self.producer.clone())?;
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
                update.frames.push(Frame {
                    input: frame.summary().clone(),
                    valid_samples_offered: self.detector.statistics().valid_samples_observed
                        - before,
                    diagnostics,
                    candidates,
                    detector_resets: outcome.resets().to_vec(),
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
