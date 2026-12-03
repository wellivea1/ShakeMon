//! One declared vertical-only station as a bounded lane (ADR-0114 stage 1b).
//!
//! Composes the shared detector-input front end in its declared-vertical
//! form with the stage-1 [`VerticalMotionObserver`]. Records from any other
//! source are counted and ignored, never assembled. The lane keeps only a
//! bounded tail of recent windows for display; it derives no intensity, site
//! decision or horizontal equivalent.

use std::{collections::VecDeque, sync::Arc};

use eew_domain::UtcTimestamp;
use serde::Serialize;

use super::{StationMotionError, VerticalMotionFrame, VerticalMotionObserver};
use crate::{
    Clock, ComponentAssemblyError, DeclaredVerticalChannel, DetectorInputFrame,
    DetectorInputPipeline, DetectorInputPipelineConfig, DetectorInputPipelineError,
    NormalizedWaveformRecord, ResponseCorrectionProfile, VerticalRelease,
};

/// Recent windows kept for display. Older windows are dropped, not merged.
pub const MAX_RECENT_VERTICAL_WINDOWS: usize = 32;

#[derive(Debug, thiserror::Error)]
pub enum VerticalLaneError {
    #[error(
        "vertical-only motion supports only the anchor (/5) or Nyquist-regularized (/6) response"
    )]
    UnsupportedResponse,
    #[error(transparent)]
    Assembly(#[from] ComponentAssemblyError),
    #[error(transparent)]
    Pipeline(#[from] DetectorInputPipelineError),
    #[error(transparent)]
    Motion(#[from] StationMotionError),
}

/// One observed window of the declared vertical channel.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct VerticalMotionWindow {
    pub window_index: i64,
    pub window_start_utc: UtcTimestamp,
    pub window_end_exclusive_utc: UtcTimestamp,
    /// Capture record that anchored this window's timing basis.
    pub reference_capture_record_id: String,
    pub motion: VerticalMotionFrame,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
pub struct VerticalLaneCounters {
    /// Records of the declared source given to the pipeline.
    pub records_admitted: u64,
    /// Records of other sources, counted and not assembled.
    pub records_other_source: u64,
    pub windows: u64,
    pub pga_available: u64,
    pub pgv_available: u64,
    pub resets: u64,
}

pub struct VerticalMotionLane {
    declared: DeclaredVerticalChannel,
    response: ResponseCorrectionProfile,
    pipeline: DetectorInputPipeline,
    observer: VerticalMotionObserver,
    recent: VecDeque<VerticalMotionWindow>,
    counters: VerticalLaneCounters,
}

impl VerticalMotionLane {
    /// Builds the declared-vertical pipeline and the observer for the
    /// pipeline's own response profile, so the two cannot disagree.
    pub fn new(
        config: DetectorInputPipelineConfig,
        declared: DeclaredVerticalChannel,
        release: VerticalRelease,
        wait_nanos: u64,
    ) -> Result<Self, VerticalLaneError> {
        let response = config.response_correction_profile();
        let observer = match response {
            ResponseCorrectionProfile::CompensatedAnchorV5 => VerticalMotionObserver::new(1)?,
            ResponseCorrectionProfile::NyquistRegularizedV6 => {
                VerticalMotionObserver::for_nyquist_regularized_response(1)?
            }
            _ => return Err(VerticalLaneError::UnsupportedResponse),
        };
        let pipeline = DetectorInputPipeline::with_declared_vertical_wait(
            config, &declared, release, wait_nanos,
        )?;
        Ok(Self {
            declared,
            response,
            pipeline,
            observer,
            recent: VecDeque::new(),
            counters: VerticalLaneCounters::default(),
        })
    }

    #[must_use]
    pub fn declared(&self) -> &DeclaredVerticalChannel {
        &self.declared
    }

    #[must_use]
    pub const fn response(&self) -> ResponseCorrectionProfile {
        self.response
    }

    #[must_use]
    pub const fn counters(&self) -> VerticalLaneCounters {
        self.counters
    }

    /// Recent windows, oldest first.
    pub fn recent(&self) -> impl ExactSizeIterator<Item = &VerticalMotionWindow> {
        self.recent.iter()
    }

    /// Offers one admitted record. Only the declared source is assembled.
    pub fn ingest(
        &mut self,
        record: &Arc<NormalizedWaveformRecord>,
        clock: &dyn Clock,
    ) -> Result<Vec<VerticalMotionWindow>, VerticalLaneError> {
        if record.admitted_miniseed().source().source().canonical() != self.declared.source() {
            self.counters.records_other_source =
                self.counters.records_other_source.saturating_add(1);
            return Ok(Vec::new());
        }
        let frames = self.pipeline.ingest(record, clock)?.into_frames();
        self.counters.records_admitted = self.counters.records_admitted.saturating_add(1);
        self.observe(&frames)
    }

    /// Releases windows whose bounded coverage wait has expired.
    pub fn advance(
        &mut self,
        clock: &dyn Clock,
    ) -> Result<Vec<VerticalMotionWindow>, VerticalLaneError> {
        let frames = self.pipeline.advance(clock)?;
        self.observe(&frames)
    }

    /// Flushes every pending window at the end of input.
    pub fn finish(
        &mut self,
        clock: &dyn Clock,
    ) -> Result<Vec<VerticalMotionWindow>, VerticalLaneError> {
        let frames = self.pipeline.finish(clock)?;
        self.observe(&frames)
    }

    fn observe(
        &mut self,
        frames: &[DetectorInputFrame],
    ) -> Result<Vec<VerticalMotionWindow>, VerticalLaneError> {
        let mut windows = Vec::with_capacity(frames.len());
        for frame in frames {
            let motion = self.observer.observe(frame)?;
            let basis = &frame.component_window().summary().window_timing_basis;
            self.counters.windows = self.counters.windows.saturating_add(1);
            self.counters.pga_available = self
                .counters
                .pga_available
                .saturating_add(u64::from(motion.pga.vertical_peak.is_some()));
            self.counters.pgv_available = self
                .counters
                .pgv_available
                .saturating_add(u64::from(motion.pgv.vertical_peak.is_some()));
            self.counters.resets = self
                .counters
                .resets
                .saturating_add(u64::from(motion.reset.is_some()));
            windows.push(VerticalMotionWindow {
                window_index: basis.window_index,
                window_start_utc: basis.window_start_utc,
                window_end_exclusive_utc: basis.window_end_exclusive_utc,
                reference_capture_record_id: basis.reference_capture_record_id.clone(),
                motion,
            });
        }
        for window in &windows {
            if self.recent.len() == MAX_RECENT_VERTICAL_WINDOWS {
                let _oldest = self.recent.pop_front();
            }
            self.recent.push_back(window.clone());
        }
        Ok(windows)
    }
}
