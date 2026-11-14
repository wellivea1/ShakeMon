//! Development station processing at the actual receipt-clock boundary.
//!
//! Uses the historical consumer's explicit /5 configuration and the same
//! scientific kernels, with component deadlines rather than an archive
//! watermark. This is an unselected development consumer, not a live source,
//! alert producer, or qualification of another region/instrument.

use std::sync::Arc;

use eew_core::{Clock, DetectorInputFrame, DetectorInputPipeline, NormalizedWaveformRecord};
use eew_detect::recursive_sta_lta::Detector;
use eew_protocol::{ProducerIdentity, ProductEnvelope, ProtocolTimestamp, Revision, Sha256Hex};
use eew_station::{StationError, StationProcessor, StationProcessorConfig};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

type Processor = StationProcessor<Detector, fn(f64) -> Result<Detector, StationError>>;

pub mod motion;
pub mod nowcast;
pub mod view;

pub fn native_operation(product: &ProductEnvelope) -> eew_protocol::Operation {
    if product.lifecycle == eew_protocol::Lifecycle::Expired {
        eew_protocol::Operation::Expire
    } else if product.lifecycle == eew_protocol::Lifecycle::Cancelled {
        eew_protocol::Operation::Cancel
    } else {
        eew_protocol::Operation::Upsert
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Summary {
    pub configuration_sha256: String,
    pub records_consumed: u64,
    pub frames_consumed: u64,
    pub frames_available: u64,
    pub candidates: u64,
    pub picks: u64,
    pub continuity_resets: u64,
    pub failure: Option<String>,
    pub warning_capability: bool,
}

/// A hard failure stops processing until explicit continuity invalidation.
/// No failed frame is skipped while preserving downstream state.
pub struct DevelopmentStationProcessor {
    pipeline: DetectorInputPipeline,
    processor: Processor,
    producer: ProducerIdentity,
    summary: Summary,
    motion: Option<motion::Publisher>,
    nowcast: Option<nowcast::Publisher>,
    source: Option<crate::source::live::Publisher>,
}

impl DevelopmentStationProcessor {
    pub fn new(mut producer: ProducerIdentity) -> Result<Self, crate::BackendError> {
        let config = configuration()?;
        let bytes = serde_json::to_vec(&(
            "eew-backend/development-station-deadline/1",
            config,
            "component_release_policy:deadline",
            StationProcessorConfig::unselected(),
            eew_detect::recursive_sta_lta::Config::unselected(),
        ))
        .map_err(|error| failed(error.to_string()))?;
        let digest = format!("{:x}", Sha256::digest(bytes));
        producer.configuration_sha256 =
            Sha256Hex::parse(&digest).map_err(|error| failed(error.to_string()))?;
        Ok(Self {
            pipeline: DetectorInputPipeline::new(config),
            processor: station_processor()?,
            producer,
            motion: None,
            nowcast: None,
            source: None,
            summary: Summary {
                configuration_sha256: digest,
                records_consumed: 0,
                frames_consumed: 0,
                frames_available: 0,
                candidates: 0,
                picks: 0,
                continuity_resets: 0,
                failure: None,
                warning_capability: false,
            },
        })
    }

    pub fn enable_motion(
        &mut self,
        authority: &str,
        start: eew_domain::UtcTimestamp,
    ) -> Result<(), crate::BackendError> {
        if self.motion.is_some() || self.summary.records_consumed != 0 {
            return Err(failed(
                "motion requires a fresh station processor".to_owned(),
            ));
        }
        self.motion = Some(motion::Publisher::new(
            &self.producer,
            &self.summary.configuration_sha256,
            authority,
            start,
        )?);
        Ok(())
    }

    pub fn motion_summary(&self) -> Option<&motion::Summary> {
        self.motion.as_ref().map(|m| &m.summary)
    }

    pub fn enable_direct_nowcast(&mut self, bytes: &[u8]) -> Result<(), crate::BackendError> {
        if self.nowcast.is_some() || self.summary.records_consumed != 0 {
            return Err(failed(
                "direct nowcast requires a fresh station processor".to_owned(),
            ));
        }
        let motion = self
            .motion
            .as_ref()
            .ok_or_else(|| failed("direct nowcast requires independent motion".to_owned()))?;
        let (authority, start) = motion.authority();
        self.nowcast = Some(nowcast::Publisher::new(
            &self.producer,
            bytes,
            authority,
            start,
            &motion.summary.configuration_sha256,
        )?);
        Ok(())
    }

    pub fn nowcast_summary(&self) -> Option<&nowcast::Summary> {
        self.nowcast.as_ref().map(|n| &n.summary)
    }
    pub fn nowcast_configuration(&self) -> Option<&[u8]> {
        self.nowcast.as_ref().map(|n| n.original_config())
    }

    pub fn summary(&self) -> &Summary {
        &self.summary
    }

    pub fn enable_source(
        &mut self,
        bytes: &[u8],
        authority: &str,
        start: eew_domain::UtcTimestamp,
    ) -> Result<(), crate::BackendError> {
        if self.source.is_some() || self.summary.records_consumed != 0 {
            return Err(failed(
                "source requires a fresh station processor".to_owned(),
            ));
        }
        self.source = Some(crate::source::live::Publisher::new(
            &self.producer,
            bytes,
            authority,
            start,
        )?);
        Ok(())
    }
    pub fn source_summary(&self) -> Option<&crate::source::live::Summary> {
        self.source.as_ref().map(|source| &source.summary)
    }
    pub fn source_configuration(&self) -> Option<&[u8]> {
        self.source.as_ref().map(|source| source.original_config())
    }

    pub fn ingest(
        &mut self,
        record: &Arc<NormalizedWaveformRecord>,
        clock: &dyn Clock,
    ) -> Result<Vec<ProductEnvelope>, crate::BackendError> {
        self.ensure_running()?;
        let mut withdrawals = Vec::new();
        if let Some(source) = self.source.as_mut() {
            let result = source.register(record, clock);
            withdrawals = self.source_result(result.map(|()| Vec::new()), clock)?;
        }
        if let Some(motion) = self.motion.as_mut() {
            let result = motion.register(record);
            self.admit(result)?;
        }
        let result = self.pipeline.ingest(record, clock);
        let frames = self.admit(result.map(|result| result.into_frames()))?;
        self.summary.records_consumed = self.summary.records_consumed.saturating_add(1);
        let mut products = self.observe(frames, clock)?;
        if withdrawals.is_empty() {
            return Ok(products);
        }
        withdrawals.append(&mut products);
        Ok(withdrawals)
    }

    pub fn advance(
        &mut self,
        clock: &dyn Clock,
    ) -> Result<Vec<ProductEnvelope>, crate::BackendError> {
        self.ensure_running()?;
        let result = self.pipeline.advance(clock);
        let frames = self.admit(result)?;
        self.observe(frames, clock)
    }

    pub fn finish(
        &mut self,
        clock: &dyn Clock,
    ) -> Result<Vec<ProductEnvelope>, crate::BackendError> {
        self.ensure_running()?;
        let result = self.pipeline.finish(clock);
        let frames = self.admit(result)?;
        let mut products = self.observe(frames, clock)?;
        if self.motion.is_some() {
            let now = self.admit(clock.now())?;
            let result = self
                .motion
                .as_mut()
                .map(|motion| motion.expire(now, true))
                .transpose();
            products.extend(self.admit(result)?.into_iter().flatten());
        }
        self.project_direct_nowcast(&mut products, clock)?;
        if let Some(source) = self.source.as_mut() {
            source.invalidate();
            let result = source.update(&[], clock);
            products.extend(self.source_result(result, clock)?);
        }
        Ok(products)
    }

    /// Discards pending component and detector/refinement state together.
    /// Original returned products remain immutable caller-owned records.
    pub fn invalidate(&mut self) -> Result<(), crate::BackendError> {
        self.pipeline = DetectorInputPipeline::new(configuration()?);
        self.processor = station_processor()?;
        if let Some(motion) = self.motion.as_mut() {
            motion.invalidate()?;
        }
        if let Some(nowcast) = self.nowcast.as_mut() {
            nowcast.invalidate();
        }
        if let Some(source) = self.source.as_mut() {
            source.invalidate();
        }
        self.summary.failure = None;
        self.summary.continuity_resets = self.summary.continuity_resets.saturating_add(1);
        Ok(())
    }

    /// Resets after the daemon withdrew its admitted native motion cut.
    /// Discards unadmitted motion revisions and starts a new episode without
    /// emitting a conflicting second withdrawal for the previous identity.
    pub fn invalidate_after_output_withdrawal(&mut self) -> Result<(), crate::BackendError> {
        self.invalidate()?;
        if let Some(motion) = self.motion.as_mut() {
            motion.retire_withdrawn()?;
        }
        if let Some(nowcast) = self.nowcast.as_mut() {
            nowcast.retire_withdrawn()?;
        }
        if let Some(source) = self.source.as_mut() {
            source.retire_withdrawn();
        }
        Ok(())
    }

    fn ensure_running(&self) -> Result<(), crate::BackendError> {
        match &self.summary.failure {
            Some(reason) => Err(failed(reason.clone())),
            None => Ok(()),
        }
    }

    fn admit<T, E: std::fmt::Display>(
        &mut self,
        result: Result<T, E>,
    ) -> Result<T, crate::BackendError> {
        result.map_err(|error| {
            let reason = error.to_string();
            self.summary.failure = Some(reason.clone());
            failed(reason)
        })
    }

    fn observe(
        &mut self,
        frames: Vec<DetectorInputFrame>,
        clock: &dyn Clock,
    ) -> Result<Vec<ProductEnvelope>, crate::BackendError> {
        let mut products = Vec::new();
        for frame in frames {
            if let Some(motion) = self.motion.as_mut() {
                let result = motion.observe(&frame, clock);
                products.extend(self.admit(result)?);
            }
            let result = self.processor.observe(&frame, clock);
            let outcome = self.admit(result)?;
            self.summary.frames_consumed = self.summary.frames_consumed.saturating_add(1);
            if frame.canonical().is_some() {
                self.summary.frames_available = self.summary.frames_available.saturating_add(1);
            }
            for candidate in outcome.candidates() {
                let result = eew_station::envelope::candidate_envelope(
                    &self.producer,
                    ProtocolTimestamp::from_utc(candidate.created_at_utc),
                    Revision::FIRST,
                    candidate,
                );
                products.push(self.admit(result)?);
                self.summary.candidates = self.summary.candidates.saturating_add(1);
            }
            for pick in outcome.picks() {
                let Some(timing) = &pick.timing else {
                    self.summary.failure = Some("native pick has no processing timing".to_owned());
                    return Err(failed("native pick has no processing timing".to_owned()));
                };
                let result = eew_station::envelope::pick_envelope(
                    &self.producer,
                    ProtocolTimestamp::from_utc(timing.station_processing.utc.product_created_at),
                    Revision::FIRST,
                    pick,
                );
                products.push(self.admit(result)?);
                self.summary.picks = self.summary.picks.saturating_add(1);
            }
        }
        if self.motion.is_some() {
            let now = self.admit(clock.now())?;
            let result = self
                .motion
                .as_mut()
                .map(|motion| motion.expire(now, false))
                .transpose();
            products.extend(self.admit(result)?.into_iter().flatten());
        }
        self.project_direct_nowcast(&mut products, clock)?;
        if let Some(source) = self.source.as_mut() {
            let result = source.update(&products, clock);
            products.extend(self.source_result(result, clock)?);
        }
        Ok(products)
    }

    fn source_result(
        &mut self,
        result: Result<Vec<ProductEnvelope>, crate::BackendError>,
        clock: &dyn Clock,
    ) -> Result<Vec<ProductEnvelope>, crate::BackendError> {
        match result {
            Err(crate::BackendError::DevelopmentSourceCapacity { reason }) => {
                let now = self.admit(clock.now())?;
                let source = self
                    .source
                    .as_mut()
                    .ok_or_else(|| failed("source track absent after refusal".to_owned()))?;
                let result = source.disable_after_capacity(&reason, now);
                self.admit(result)
            }
            other => self.admit(other),
        }
    }

    fn project_direct_nowcast(
        &mut self,
        products: &mut Vec<ProductEnvelope>,
        clock: &dyn Clock,
    ) -> Result<(), crate::BackendError> {
        if let Some(nowcast) = self.nowcast.as_mut() {
            let result = nowcast.update(products, clock);
            products.extend(self.admit(result)?);
        }
        Ok(())
    }
}

fn configuration() -> Result<eew_core::DetectorInputPipelineConfig, crate::BackendError> {
    crate::detection::detector_input_config(Some(
        crate::HistoricalStationProcessing::CompensatedAnchorV5Development,
    ))
}

fn station_processor() -> Result<Processor, crate::BackendError> {
    StationProcessor::new(
        StationProcessorConfig::unselected(),
        crate::detection::build_detector as fn(f64) -> Result<Detector, StationError>,
    )
    .map_err(|error| failed(error.to_string()))
}

fn failed(reason: String) -> crate::BackendError {
    crate::BackendError::DevelopmentStation { reason }
}
