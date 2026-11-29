//! Historical station motion publication independent of picks and source fitting.

use std::collections::{BTreeMap, BTreeSet};

use eew_core::{DetectorInputFrame, StationMotionObserver, WoodAndersonObserver};
use eew_domain::{ContentHash, UtcTimestamp};
use eew_products::{
    geometry::GeoPoint,
    ground_motion_v2::{
        MotionInput, MotionMeasurement, MotionPeaks, STATION_MOTION_SCHEMA,
        StationMotionObservation,
    },
    intensity::{WORDEN_BILINEAR_ID, worden_bilinear_coefficients},
    station_intensity::{STATION_MMI_SCHEMA, StationMmiObservation},
};
use eew_protocol::{
    Lifecycle, LineageKind, Operation, ProducerIdentity, ProductEnvelope, ProductKind,
    ProtocolTimestamp, Revision, Sha256Hex,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    BackendError,
    archive::ArchiveRead,
    historical::{HistoricalSession, HistoricalStationProcessing},
    scenario::ScheduledProduct,
};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HistoricalMotionConfig {
    #[serde(skip_serializing_if = "is_false")]
    pub post_event_review_development: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub direct_nowcast: Option<eew_products::direct_motion::NowcastConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub motion_envelope_development: Option<eew_products::motion_envelope::EnvelopeConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub site_policy_development: Option<crate::site::policy::PolicyConfig>,
    #[serde(skip_serializing_if = "is_false")]
    pub local_magnitude_development: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub mmi_development: bool,
    pub maximum_groups: usize,
    pub maximum_products: usize,
    pub expiry_nanos: i64,
}

impl Default for HistoricalMotionConfig {
    fn default() -> Self {
        Self {
            post_event_review_development: false,
            direct_nowcast: None,
            motion_envelope_development: None,
            site_policy_development: None,
            local_magnitude_development: false,
            mmi_development: false,
            maximum_groups: 128,
            maximum_products: 20_000,
            expiry_nanos: 30_000_000_000,
        }
    }
}

fn is_false(value: &bool) -> bool {
    !value
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub struct MmiRunSummary {
    pub window_products: u64,
    pub expiry_products: u64,
    pub pga_available: u64,
    pub pgv_available: u64,
    pub qualification: &'static str,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub struct WaveformMagnitudeSummary {
    pub windows: u64,
    pub samples: u64,
    pub unavailable_windows: u64,
    pub resets: u64,
}

/// In-process waveform input. Only support and peaks reach the magnitude
/// product. The original motion product pins metadata, grids, units and quality.
#[derive(Clone, Debug)]
pub struct MagnitudeWaveformWindow {
    pub(crate) site_id: String,
    pub(crate) at_ns: u64,
    pub(crate) instrument_group: ContentHash,
    pub(crate) motion: StationMotionObservation,
    pub(crate) motion_revision: u64,
    pub(crate) motion_payload_sha256: ContentHash,
    pub(crate) waveform: eew_core::WoodAndersonFrame,
}

impl MagnitudeWaveformWindow {
    /// Accounts for the in-process samples and the original typed motion support.
    pub fn accounted_payload_bytes(&self) -> Result<usize, BackendError> {
        Ok(serde_json::to_vec(&self.motion)
            .map_err(failed)?
            .len()
            .saturating_add(
                self.waveform
                    .samples
                    .capacity()
                    .saturating_mul(std::mem::size_of::<eew_core::CanonicalZneVector>()),
            )
            .saturating_add(self.site_id.len())
            .saturating_add(std::mem::size_of::<Self>()))
    }

    /// The journal witness excludes samples and binds the exact motion parent
    /// returned in the same admitted station cut.
    pub fn station_journal_witness(
        &self,
        products: &[ProductEnvelope],
    ) -> Result<serde_json::Value, BackendError> {
        let parent = products
            .iter()
            .find(|product| {
                product.product_kind == ProductKind::StationGroundMotion
                    && product.lifecycle.is_current()
                    && product.product_id.as_str() == self.motion.observation_id
                    && product.revision.get() == self.motion_revision
            })
            .ok_or_else(|| {
                failed("magnitude waveform lacks its original station motion in the admission cut")
            })?;
        let actual_hash = ContentHash::from_bytes(
            Sha256::digest(serde_json::to_vec(&parent.payload).map_err(failed)?).into(),
        );
        if actual_hash != self.motion_payload_sha256 {
            return Err(failed("magnitude waveform station motion digest changed"));
        }
        Ok(serde_json::json!({
            "station_id":self.site_id,
            "instrument_group_sha256":self.instrument_group.to_hex(),
            "waveform_ready_monotonic":self.at_ns,
            "motion_product_id":parent.product_id,
            "motion_revision":parent.revision,
            "motion_payload_sha256":self.motion_payload_sha256.to_hex(),
            "waveform_values_sha256":self.waveform.output_values_sha256.to_hex(),
            "coefficient_bits_sha256":self.waveform.coefficient_bits_sha256.map(|digest| digest.to_hex()),
            "output_start_utc":self.waveform.output_start_utc,
            "output_end_exclusive_utc":self.waveform.output_end_exclusive_utc,
            "sample_count":self.waveform.samples.len(),
            "unavailable":self.waveform.unavailable,
            "reset":self.waveform.reset,
        }))
    }

    pub(crate) fn new(
        group: &eew_core::ComponentGroupKey,
        at_ns: u64,
        motion: &StationMotionObservation,
        envelope: &ProductEnvelope,
        waveform: eew_core::WoodAndersonFrame,
    ) -> Result<Self, BackendError> {
        Ok(Self {
            site_id: format!("{}.{}", group.network(), group.station()),
            at_ns,
            instrument_group: magnitude_group_digest(group)?,
            motion: motion.clone(),
            motion_revision: envelope.revision.get(),
            motion_payload_sha256: ContentHash::from_bytes(
                Sha256::digest(serde_json::to_vec(&envelope.payload).map_err(failed)?).into(),
            ),
            waveform,
        })
    }
}

pub(crate) fn magnitude_group_digest(
    group: &eew_core::ComponentGroupKey,
) -> Result<ContentHash, BackendError> {
    Ok(ContentHash::from_bytes(
        Sha256::digest(serde_json::to_vec(group).map_err(failed)?).into(),
    ))
}

const MAXIMUM_MAGNITUDE_SAMPLES: usize = 2_000_000;

impl HistoricalMotionConfig {
    pub fn validate(&self) -> Result<(), String> {
        if let Some(config) = &self.direct_nowcast {
            config.validate().map_err(|e| e.to_string())?;
        }
        if let Some(config) = &self.site_policy_development {
            config.validate()?;
            if self.direct_nowcast.is_none() {
                return Err("site policy requires the explicit independent motion path".to_owned());
            }
        }
        if let Some(config) = &self.motion_envelope_development {
            config.validate().map_err(|e| e.to_string())?;
            if self.direct_nowcast.is_none() {
                return Err(
                    "motion envelope requires the explicit direct nowcast producer".to_owned(),
                );
            }
        }
        if !(1..=2048).contains(&self.maximum_groups)
            || !(1..=50_000).contains(&self.maximum_products)
            || !(1_000_000_000..=600_000_000_000).contains(&self.expiry_nanos)
        {
            return Err("station motion requires bounded groups/products and expiry between 1 and 600 seconds".to_owned());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct MotionRunSummary {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub direct_nowcast: Option<crate::nowcast::NowcastSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_magnitude: Option<WaveformMagnitudeSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mmi: Option<MmiRunSummary>,
    pub enabled: bool,
    pub upstream_available: bool,
    pub unavailable_reason: Option<String>,
    pub configuration_sha256: String,
    pub frames_consumed: u64,
    pub products: u64,
    pub window_products: u64,
    pub expiry_products: u64,
    pub pga_available: u64,
    pub pgv_available: u64,
    pub native_measurements: u64,
    pub converted_measurements: u64,
    pub unavailable_measurements: u64,
    pub conversion_resets: u64,
    pub qualification: &'static str,
}

const QUALIFICATION: &str = "experimental causal finite-window 0.5–20 Hz station PGA/PGV; native and fixed-FIR converted values distinguished; modeled complete-record/frame-ready availability with zero modeled motion handoff/compute; calibrated uncertainty, source clock accuracy and broadband/strong-motion qualification unknown; no intensity, interpolation, warning or measured-latency claim";

fn failed(reason: impl std::fmt::Display) -> BackendError {
    BackendError::HistoricalSessionInvalid {
        reason: format!("station motion: {reason}"),
    }
}

fn configuration_hash(
    config: &HistoricalMotionConfig,
    pipeline: &str,
) -> Result<ContentHash, BackendError> {
    let mut hash = Sha256::new();
    hash.update(b"eew-historical-station-motion-config/1\0");
    // A downstream review toggle must not re-identify original causal products.
    let mut scientific_config = config.clone();
    scientific_config.post_event_review_development = false;
    hash.update(serde_json::to_vec(&scientific_config).map_err(failed)?);
    hash.update(pipeline.as_bytes());
    hash.update(StationMotionObserver::kernel_identity().as_bytes());
    if config.mmi_development {
        hash.update(WORDEN_BILINEAR_ID.as_bytes());
        hash.update(mmi_coefficient_hash().as_bytes());
    }
    if config.local_magnitude_development {
        hash.update(WoodAndersonObserver::kernel_identity().as_bytes());
        for coefficient in eew_products::local_magnitude::LOCAL_MAGNITUDE_COEFFICIENTS {
            hash.update(coefficient.to_bits().to_le_bytes());
        }
        hash.update(eew_products::local_magnitude::LOCAL_MAGNITUDE_ID.as_bytes());
    }
    Ok(ContentHash::from_bytes(hash.finalize().into()))
}

impl MotionRunSummary {
    pub fn unavailable(
        config: &HistoricalMotionConfig,
        pipeline: &str,
        reason: String,
    ) -> Result<Self, BackendError> {
        config.validate().map_err(failed)?;
        Ok(Self {
            direct_nowcast: config
                .direct_nowcast
                .as_ref()
                .map(|_| crate::nowcast::NowcastSummary::default()),
            local_magnitude: config
                .local_magnitude_development
                .then(WaveformMagnitudeSummary::default),
            mmi: config.mmi_development.then(|| MmiRunSummary {
                qualification: eew_products::station_intensity::QUALIFICATION,
                ..MmiRunSummary::default()
            }),
            enabled: true,
            upstream_available: false,
            unavailable_reason: Some(reason),
            configuration_sha256: configuration_hash(config, pipeline)?.to_hex(),
            frames_consumed: 0,
            products: 0,
            window_products: 0,
            expiry_products: 0,
            pga_available: 0,
            pgv_available: 0,
            native_measurements: 0,
            converted_measurements: 0,
            unavailable_measurements: 0,
            conversion_resets: 0,
            qualification: QUALIFICATION,
        })
    }
}

pub(crate) struct Publisher {
    config: HistoricalMotionConfig,
    primary: StationMotionBasis,
    joint_pdr: Option<StationMotionBasis>,
    wood_anderson: Option<WoodAndersonObserver>,
    pub magnitude_windows: Vec<MagnitudeWaveformWindow>,
    magnitude_samples: usize,
    locations: BTreeMap<(String, ContentHash), GeoPoint>,
    leases: BTreeMap<eew_core::ComponentGroupKey, MotionLease>,
    pending_expiry: BTreeMap<String, ScheduledProduct>,
    session_start: UtcTimestamp,
    evidence_class: String,
    pub summary: MotionRunSummary,
}

struct MotionLease {
    id: String,
    revision: u64,
}

struct StationMotionBasis {
    producer: ProducerIdentity,
    namespace: ContentHash,
    observer: StationMotionObserver,
    pipeline_sha256: String,
}

impl StationMotionBasis {
    fn new(
        producer: &ProducerIdentity,
        descriptor: &HistoricalSession,
        config: &HistoricalMotionConfig,
        pipeline: &str,
        selection: Option<HistoricalStationProcessing>,
    ) -> Result<Self, BackendError> {
        let config_hash = configuration_hash(config, pipeline)?;
        let mut producer = producer.clone();
        producer.component = "eew-backend/station-motion".to_owned();
        producer.configuration_sha256 = Sha256Hex::parse(&config_hash.to_hex()).map_err(failed)?;
        let mut namespace = Sha256::new();
        namespace.update(b"eew-historical-station-motion-authority/1\0");
        namespace.update(config_hash.as_bytes());
        namespace.update(
            serde_json::to_vec(&(
                &descriptor.session_id,
                &descriptor.provider,
                &descriptor.endpoint,
                descriptor.start_unix_nanos,
            ))
            .map_err(failed)?,
        );
        let observer = match selection {
            Some(
                HistoricalStationProcessing::NyquistRegularizedV6Development
                | HistoricalStationProcessing::LafPdrJointDevelopment,
            ) => StationMotionObserver::for_nyquist_regularized_response(config.maximum_groups),
            Some(HistoricalStationProcessing::RpvPhaseSlopeDevelopment) => {
                StationMotionObserver::for_rpv_phase_slope_response(config.maximum_groups)
            }
            Some(HistoricalStationProcessing::PdrFixedDevelopment) => {
                StationMotionObserver::for_pdr_fixed_response(config.maximum_groups)
            }
            _ => StationMotionObserver::new(config.maximum_groups),
        }
        .map_err(failed)?;
        Ok(Self {
            producer,
            namespace: ContentHash::from_bytes(namespace.finalize().into()),
            observer,
            pipeline_sha256: pipeline.to_owned(),
        })
    }
}

impl Publisher {
    pub fn new(
        producer: &ProducerIdentity,
        descriptor: &HistoricalSession,
        archive: &ArchiveRead,
        run_pipeline: &str,
        primary_pipeline: &str,
        joint_pdr_pipeline: Option<&str>,
    ) -> Result<Option<Self>, BackendError> {
        let Some(config) = descriptor.station_motion_development.as_ref() else {
            return Ok(None);
        };
        config.validate().map_err(failed)?;

        let primary = StationMotionBasis::new(
            producer,
            descriptor,
            config,
            primary_pipeline,
            descriptor.station_processing,
        )?;
        let joint_pdr = joint_pdr_pipeline
            .map(|pipeline| {
                StationMotionBasis::new(
                    producer,
                    descriptor,
                    config,
                    pipeline,
                    Some(HistoricalStationProcessing::PdrFixedDevelopment),
                )
            })
            .transpose()?;
        let mut locations = BTreeMap::new();
        for record in archive.normalized() {
            let epoch = record.metadata().epoch();
            let point = GeoPoint::new(
                epoch.latitude_degrees(),
                epoch.longitude_degrees(),
                (epoch.depth_meters() - epoch.elevation_meters()) / 1000.0,
            )
            .map_err(failed)?;
            let _previous = locations.insert(
                (
                    record
                        .admitted_miniseed()
                        .source()
                        .source()
                        .canonical()
                        .to_owned(),
                    epoch.epoch_sha256(),
                ),
                point,
            );
        }
        let mut summary =
            MotionRunSummary::unavailable(config, run_pipeline, "not run".to_owned())?;
        summary.upstream_available = true;
        summary.unavailable_reason = None;
        Ok(Some(Self {
            config: config.clone(),
            primary,
            joint_pdr,
            wood_anderson: config
                .local_magnitude_development
                .then(|| WoodAndersonObserver::new(config.maximum_groups))
                .transpose()
                .map_err(failed)?,
            magnitude_windows: Vec::new(),
            magnitude_samples: 0,
            locations,
            leases: BTreeMap::new(),
            pending_expiry: BTreeMap::new(),
            session_start: UtcTimestamp::from_unix_nanos(descriptor.start_unix_nanos)
                .map_err(failed)?,
            evidence_class: descriptor.evidence_class.clone(),
            summary,
        }))
    }

    pub fn observe(
        &mut self,
        frame: &DetectorInputFrame,
    ) -> Result<Vec<ScheduledProduct>, BackendError> {
        let available = frame.summary().processing_completed_at_utc;
        let offset = available
            .unix_nanos()
            .checked_sub(self.session_start.unix_nanos())
            .and_then(|n| u64::try_from(n).ok())
            .ok_or_else(|| failed("availability before session"))?;
        let mut scheduled = self.expire_due(Some(offset))?;
        let new_products = if self.config.mmi_development { 2 } else { 1 };
        if self
            .summary
            .products
            .checked_add(new_products)
            .is_none_or(|total| {
                total > u64::try_from(self.config.maximum_products).unwrap_or(u64::MAX)
            })
        {
            return Err(failed(
                "complete run exceeded the motion product limit; no prefix is adopted",
            ));
        }
        let group = &frame.component_window().summary().group;
        let basis = if let Some(pdr) = self.joint_pdr.as_mut()
            && eew_core::ResponseCorrectionProfile::is_registered_pdr_fixed_group(group)
        {
            pdr
        } else {
            &mut self.primary
        };
        let motion = basis.observer.observe(frame).map_err(failed)?;
        let previous = self.leases.get(group);
        let (id, revision) = if let Some(lease) =
            previous.filter(|lease| self.pending_expiry.contains_key(&lease.id))
        {
            let revision = lease
                .revision
                .checked_add(1)
                .ok_or_else(|| failed("revision exhausted"))?;
            (lease.id.clone(), revision)
        } else {
            let mut hash = Sha256::new();
            hash.update(basis.namespace.as_bytes());
            hash.update(serde_json::to_vec(group).map_err(failed)?);
            if previous.is_some() {
                // Expiry is terminal. Start a distinct lease at the first
                // causal availability after expiry, including a tie at expiry.
                hash.update(b"\0renewed-station-motion\0");
                hash.update(offset.to_be_bytes());
            }
            (
                format!(
                    "station-motion.{}",
                    ContentHash::from_bytes(hash.finalize().into()).to_hex()
                ),
                1,
            )
        };
        let location = metadata_location(frame, &self.locations);
        let (envelope, value) = native_window(
            frame,
            &motion,
            WindowContext {
                producer: &basis.producer,
                id: &id,
                revision,
                location,
                session_start: self.session_start,
                evidence_class: &self.evidence_class,
                pipeline_sha256: &basis.pipeline_sha256,
                expiry_nanos: self.config.expiry_nanos,
                qualification: QUALIFICATION,
                available_at: available,
            },
        )?;
        let _previous = self
            .leases
            .insert(group.clone(), MotionLease { id, revision });
        self.summary.frames_consumed += 1;
        self.summary.products += 1;
        self.summary.window_products += 1;
        self.summary.conversion_resets += u64::from(motion.reset.is_some());
        for metric in [&value.pga, &value.pgv] {
            if metric.peaks.is_some() {
                if metric.coefficient_bits_sha256.is_some() {
                    self.summary.converted_measurements += 1;
                } else {
                    self.summary.native_measurements += 1;
                }
            } else {
                self.summary.unavailable_measurements += 1;
            }
        }
        self.summary.pga_available += u64::from(value.pga.peaks.is_some());
        self.summary.pgv_available += u64::from(value.pgv.peaks.is_some());
        if let Some(observer) = self.wood_anderson.as_mut() {
            let waveform = observer.observe(frame).map_err(failed)?;
            self.magnitude_samples = self
                .magnitude_samples
                .checked_add(waveform.samples.len())
                .ok_or_else(|| failed("magnitude sample counter overflow"))?;
            if self.magnitude_samples > MAXIMUM_MAGNITUDE_SAMPLES
                || self.magnitude_windows.len() >= self.config.maximum_products
            {
                return Err(failed(
                    "complete waveform magnitude input exceeds its bounded window/sample capacity; no prefix is adopted",
                ));
            }
            if let Some(summary) = self.summary.local_magnitude.as_mut() {
                summary.windows += 1;
                summary.samples += u64::try_from(waveform.samples.len()).map_err(failed)?;
                summary.unavailable_windows += u64::from(waveform.unavailable.is_some());
                summary.resets += u64::from(waveform.reset.is_some());
            }
            self.magnitude_windows.push(MagnitudeWaveformWindow::new(
                group, offset, &value, &envelope, waveform,
            )?);
        }
        self.schedule_expiry(&envelope, offset)?;
        let mmi = if self.config.mmi_development {
            Some(self.mmi_product(&envelope, value, offset)?)
        } else {
            None
        };
        scheduled.push(ScheduledProduct {
            at_ns: offset,
            operation: Operation::Upsert,
            envelope,
        });
        if let Some(product) = mmi {
            self.schedule_expiry(&product.envelope, offset)?;
            self.summary.products += 1;
            scheduled.push(product);
        }
        Ok(scheduled)
    }

    fn mmi_product(
        &mut self,
        parent: &ProductEnvelope,
        motion: StationMotionObservation,
        offset: u64,
    ) -> Result<ScheduledProduct, BackendError> {
        let id = format!("station-mmi.{}", parent.product_id.as_str());
        let payload_hash = ContentHash::from_bytes(
            Sha256::digest(serde_json::to_vec(&parent.payload).map_err(failed)?).into(),
        );
        let model_hash = mmi_coefficient_hash();
        let value = StationMmiObservation::from_motion(
            id.clone(),
            motion,
            parent.revision.get(),
            payload_hash.to_hex(),
            model_hash.to_hex(),
        )
        .map_err(failed)?;
        let mut producer = self.primary.producer.clone();
        producer.component = "eew-backend/station-intensity".to_owned();
        let mut input = crate::scenario::lineage(LineageKind::Product, parent.product_id.as_str())?;
        input.sha256 = Some(Sha256Hex::parse(&payload_hash.to_hex()).map_err(failed)?);
        let mut model = crate::scenario::lineage(LineageKind::Model, WORDEN_BILINEAR_ID)?;
        model.sha256 = Some(Sha256Hex::parse(&model_hash.to_hex()).map_err(failed)?);
        let mut envelope = crate::scenario::envelope(
            &producer,
            parent.created_utc,
            &id,
            ProductKind::StationGroundMotion,
            STATION_MMI_SCHEMA,
            parent.revision,
            Lifecycle::Active,
            vec![input, model],
            serde_json::to_value(&value).map_err(failed)?,
        )?;
        envelope.expiry_utc = parent.expiry_utc;
        if let Some(summary) = self.summary.mmi.as_mut() {
            summary.window_products += 1;
            summary.pga_available += u64::from(value.pga.estimate.is_some());
            summary.pgv_available += u64::from(value.pgv.estimate.is_some());
        }
        Ok(ScheduledProduct {
            at_ns: offset,
            operation: Operation::Upsert,
            envelope,
        })
    }

    fn schedule_expiry(
        &mut self,
        envelope: &ProductEnvelope,
        offset: u64,
    ) -> Result<(), BackendError> {
        let expiry_ns = offset
            .checked_add(u64::try_from(self.config.expiry_nanos).map_err(failed)?)
            .ok_or_else(|| failed("expiry offset overflow"))?;
        let mut expired = envelope.clone();
        expired.revision = expired
            .revision
            .next()
            .ok_or_else(|| failed("expiry revision exhausted"))?;
        expired.lifecycle = Lifecycle::Expired;
        expired.created_utc = expired.expiry_utc.ok_or_else(|| failed("missing expiry"))?;
        expired.effective_utc = expired.created_utc;
        expired.status_reason = Some(
            if envelope.payload_schema_version == STATION_MMI_SCHEMA {
                "modeled station MMI lease expired without a newer window"
            } else {
                "modeled station motion lease expired without a newer window"
            }
            .to_owned(),
        );
        let _old = self.pending_expiry.insert(
            expired.product_id.as_str().to_owned(),
            ScheduledProduct {
                at_ns: expiry_ns,
                operation: Operation::Expire,
                envelope: expired,
            },
        );
        Ok(())
    }

    pub fn finish(&mut self) -> Result<Vec<ScheduledProduct>, BackendError> {
        self.expire_due(None)
    }

    fn expire_due(&mut self, through: Option<u64>) -> Result<Vec<ScheduledProduct>, BackendError> {
        let due = self
            .pending_expiry
            .iter()
            .filter(|(_, event)| through.is_none_or(|time| event.at_ns <= time))
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>();
        if self.summary.products + u64::try_from(due.len()).map_err(failed)?
            > u64::try_from(self.config.maximum_products).map_err(failed)?
        {
            return Err(failed("motion expiry exceeds complete-run product limit"));
        }
        let mut scheduled = Vec::new();
        for id in due {
            if let Some(event) = self.pending_expiry.remove(&id) {
                self.summary.products += 1;
                if event.envelope.payload_schema_version == STATION_MMI_SCHEMA {
                    if let Some(summary) = self.summary.mmi.as_mut() {
                        summary.expiry_products += 1;
                    }
                } else {
                    self.summary.expiry_products += 1;
                }
                scheduled.push(event);
            }
        }
        scheduled.sort_by_key(|event| event.at_ns);
        Ok(scheduled)
    }
}

/// Geometry comes from independently admitted metadata, including when physical
/// correction is unavailable. Every contributing epoch must agree; a missing
/// registration or conflicting position withholds the marker.
pub(crate) fn metadata_location(
    frame: &DetectorInputFrame,
    locations: &BTreeMap<(String, ContentHash), GeoPoint>,
) -> Option<GeoPoint> {
    let mut point = None;
    for record in frame.component_window().records() {
        let epoch = record.metadata().epoch();
        let registered =
            locations.get(&(epoch.source().canonical().to_owned(), epoch.epoch_sha256()))?;
        if point.is_some_and(|previous| previous != *registered) {
            return None;
        }
        point = Some(*registered);
    }
    point
}

pub(crate) struct WindowContext<'a> {
    pub producer: &'a ProducerIdentity,
    pub id: &'a str,
    pub revision: u64,
    pub location: Option<GeoPoint>,
    pub session_start: UtcTimestamp,
    pub evidence_class: &'a str,
    pub pipeline_sha256: &'a str,
    pub expiry_nanos: i64,
    pub qualification: &'a str,
    pub available_at: UtcTimestamp,
}

/// Shared native product projection; numerical conversion stays in the core observer.
pub(crate) fn native_window(
    frame: &DetectorInputFrame,
    motion: &eew_core::StationMotionFrame,
    context: WindowContext<'_>,
) -> Result<(ProductEnvelope, StationMotionObservation), BackendError> {
    let group = &frame.component_window().summary().group;
    let available = context.available_at;
    let inputs = frame
        .basis()
        .map(|basis| {
            basis
                .inputs
                .iter()
                .map(|input| MotionInput {
                    canonical_source: input.canonical_source.clone(),
                    metadata_snapshot_sha256: group.metadata_snapshot_sha256().to_hex(),
                    metadata_epoch_sha256: input.metadata_epoch_sha256.to_hex(),
                    response_sha256: input.response_sha256.to_hex(),
                    resampled_values_sha256: input.input_resampled_value_sha256.to_hex(),
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let health = &frame.response_correction().summary().health_assessed_window;
    let clipped = if health.channels.iter().any(|channel| {
        matches!(
            channel.clipping,
            eew_core::RepeatedRailAssessment::Detected { .. }
        ) || channel.data_quality_flags.digitizer_clipping == eew_core::DataQualityFlagState::Set
    }) {
        Some(true)
    } else if health.channels.iter().all(|channel| {
        matches!(
            channel.clipping,
            eew_core::RepeatedRailAssessment::NoRepeatedRun { .. }
        ) && channel.data_quality_flags.digitizer_clipping == eew_core::DataQualityFlagState::Clear
    }) {
        Some(false)
    } else {
        None
    };
    let value = StationMotionObservation {
        schema_version: STATION_MOTION_SCHEMA.to_owned(),
        observation_id: context.id.to_owned(),
        station_id: format!(
            "{}.{}.{}",
            group.network(),
            group.station(),
            group.location()
        ),
        component_group: group.channel_family().to_owned(),
        location: context.location,
        waveform_provider: group.waveform_provider().to_string(),
        waveform_endpoint: group.waveform_endpoint().to_string(),
        evidence_class: context.evidence_class.to_owned(),
        causality: eew_products::ground_motion::Causality::Causal,
        session_start_utc: context.session_start,
        available_at_utc: available,
        input_unit: frame.unit().map(|unit| unit.stationxml_symbol().to_owned()),
        pga: measurement(&motion.pga)?,
        pgv: measurement(&motion.pgv)?,
        inputs,
        pipeline_identity: frame.summary().pipeline_identity.to_owned(),
        pipeline_configuration_sha256: context.pipeline_sha256.to_owned(),
        sample_rate_hz: 50,
        passband_hz: [0.5, 20.0],
        core_signal_group_delay_nanos: frame.signal_group_delay_nanos(),
        instrument_residual_delay_nanos: frame.summary().instrument_residual_delay_nanos,
        source_clock_accuracy: "unknown".to_owned(),
        quality: enum_label(&health.station_health.level)?,
        amplitude_recommendation: enum_label(&health.station_health.amplitude_recommendation)?,
        clipped,
        conversion_reset: motion.reset.as_ref().map(enum_label).transpose()?,
        experimental: true,
        warning_capability: false,
        qualification: context.qualification.to_owned(),
    };
    value.validate().map_err(failed)?;
    let mut payload = serde_json::to_value(&value).map_err(failed)?;
    payload["input_frame_summary"] = serde_json::to_value(frame.summary()).map_err(failed)?;
    payload["orientation_summary"] =
        serde_json::to_value(frame.orientation().summary()).map_err(failed)?;
    payload["waveform_health"] = serde_json::to_value(health).map_err(failed)?;
    payload["location_basis"] = serde_json::to_value(context.location.and_then(|_| {
        frame
            .basis()
            .and_then(|basis| basis.inputs.first())
            .map(|input| input.canonical_source.as_str())
            .or_else(|| {
                frame
                    .component_window()
                    .records()
                    .first()
                    .map(|record| record.metadata().epoch().source().canonical())
            })
    }))
    .map_err(failed)?;
    payload["coefficient_digest_representation"] = serde_json::json!(
        "ordered causal FIR lag coefficients; little-endian IEEE754 binary64 bits"
    );
    let created = ProtocolTimestamp::from_utc(available);
    let mut lineage = vec![crate::scenario::lineage(
        LineageKind::Model,
        eew_core::STATION_MOTION_IDENTITY,
    )?];
    if let Some(design) = frame
        .response_correction()
        .summary()
        .channels
        .iter()
        .filter_map(|channel| channel.design.as_ref())
        .find_map(|design| match &design.implementation {
            eew_core::ResponseCorrectionImplementation::PdrFixed { design } => Some(design),
            _ => None,
        })
    {
        for (artifact, digest) in [
            (
                "eew-core/pdr-fixed-development/1.sos",
                design.original_sos_sha256,
            ),
            (
                "eew-core/pdr-fixed-development/1.fir",
                design.original_residual_fir_sha256,
            ),
        ] {
            let mut reference = crate::scenario::lineage(LineageKind::Model, artifact)?;
            reference.sha256 = Some(Sha256Hex::from_content_hash(digest));
            lineage.push(reference);
        }
    }
    for input in &value.inputs {
        let mut reference = crate::scenario::lineage(
            LineageKind::ProviderObject,
            &format!("{}:{}", input.canonical_source, input.metadata_epoch_sha256),
        )?;
        reference.sha256 = Some(Sha256Hex::parse(&input.metadata_snapshot_sha256).map_err(failed)?);
        lineage.push(reference);
    }
    if value.inputs.is_empty() && context.location.is_some() {
        // Coordinate provenance is not a fabricated resampled/physical input.
        let mut seen = BTreeSet::new();
        for record in frame.component_window().records() {
            let metadata = record.metadata();
            let epoch = metadata.epoch();
            let id = format!(
                "{}:{}",
                epoch.source().canonical(),
                epoch.epoch_sha256().to_hex()
            );
            if seen.insert(id.clone()) {
                let mut reference = crate::scenario::lineage(LineageKind::ProviderObject, &id)?;
                reference.sha256 = Some(
                    Sha256Hex::parse(&metadata.snapshot().raw_sha256().to_hex()).map_err(failed)?,
                );
                lineage.push(reference);
            }
        }
    }
    let mut envelope = crate::scenario::envelope(
        context.producer,
        created,
        context.id,
        ProductKind::StationGroundMotion,
        STATION_MOTION_SCHEMA,
        Revision::new(context.revision).map_err(failed)?,
        Lifecycle::Active,
        lineage,
        payload,
    )?;
    let expiry = available
        .unix_nanos()
        .checked_add(context.expiry_nanos)
        .ok_or_else(|| failed("expiry overflow"))?;
    envelope.expiry_utc = Some(ProtocolTimestamp::from_utc(
        UtcTimestamp::from_unix_nanos(expiry).map_err(failed)?,
    ));
    Ok((envelope, value))
}

fn mmi_coefficient_hash() -> ContentHash {
    let mut hash = Sha256::new();
    for coefficient in worden_bilinear_coefficients().into_iter().flatten() {
        hash.update(coefficient.to_le_bytes());
    }
    ContentHash::from_bytes(hash.finalize().into())
}

fn enum_label(value: &impl Serialize) -> Result<String, BackendError> {
    serde_json::to_value(value)
        .map_err(failed)?
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| failed("enum label"))
}

fn measurement(value: &eew_core::WindowMotion) -> Result<MotionMeasurement, BackendError> {
    Ok(MotionMeasurement {
        units: match value.unit {
            eew_core::PhysicalUnit::MetresPerSecondSquared => "m/s^2",
            eew_core::PhysicalUnit::MetresPerSecond => "m/s",
            eew_core::PhysicalUnit::Metres => "m",
        }
        .to_owned(),
        peaks: value.peaks.as_ref().map(|peaks| MotionPeaks {
            z_up: peaks.z_up,
            north: peaks.north,
            east: peaks.east,
            horizontal_vector: peaks.horizontal_vector,
            three_component_vector: peaks.three_component_vector,
        }),
        unavailable_reason: value.unavailable.as_ref().map(enum_label).transpose()?,
        valid_grid_start_utc: value.valid_grid_start_utc,
        valid_grid_end_exclusive_utc: value.valid_grid_end_exclusive_utc,
        valid_sample_count: u64::try_from(value.valid_sample_count).map_err(failed)?,
        method: value.method.to_owned(),
        conversion_delay_nanos: value.conversion_delay_nanos,
        conversion_history_samples: u64::try_from(value.conversion_history_samples)
            .map_err(failed)?,
        coefficient_bits_sha256: value.coefficient_bits_sha256.map(|hash| hash.to_hex()),
        sigma_ln: None,
        uncertainty_basis: None,
    })
}

#[cfg(test)]
mod mmi_tests {
    use super::*;

    #[test]
    fn envelope_opt_in_requires_the_explicit_direct_producer() {
        let mut config=HistoricalMotionConfig {motion_envelope_development:Some(eew_products::motion_envelope::EnvelopeConfig {
            policy_id:eew_products::motion_envelope::POLICY_ID.to_owned(),conversion:eew_products::source_intensity::FieldConfig {
                component_model_id:eew_products::source_intensity::COMPONENT_MODEL_ID.to_owned(),gmice_model_id:eew_products::intensity::WORDEN_BILINEAR_ID.to_owned(),
                region:eew_products::source_intensity::Region::California,distance_basis:eew_products::source_intensity::DistanceBasis::PointHypocentralRuptureScenario},
            include_mmi:false,maximum_pairs:128}),..Default::default()};
        assert!(config.validate().is_err());
        config.direct_nowcast = Some(eew_products::direct_motion::NowcastConfig {
            grid: eew_products::grid::Grid::new("fixture", 34.0, 35.0, -118.0, -117.0, 2, 2)
                .unwrap(),
            radius_km: 60.0,
            decay_exponent: 1.2,
            extrapolation_radius_km: 10.0,
            maximum_data_age_nanos: 10_000_000_000,
        });
        assert!(config.validate().is_ok());
        config
            .motion_envelope_development
            .as_mut()
            .unwrap()
            .maximum_pairs = 0;
        assert!(config.validate().is_err());
    }
    #[test]
    fn coefficient_bits_and_legacy_default_configuration_are_pinned() -> Result<(), BackendError> {
        assert_eq!(
            mmi_coefficient_hash().to_hex(),
            eew_products::intensity::WORDEN_BILINEAR_COEFFICIENT_BITS_SHA256
        );
        let default = HistoricalMotionConfig::default();
        assert_eq!(
            serde_json::to_value(&default).map_err(failed)?,
            serde_json::json!({"maximum_groups":128,"maximum_products":20000,"expiry_nanos":30000000000_i64})
        );
        let pipeline = "33313de296d49ed45b7d38b8d3c3baaf3de77d671d5cd4fd25a24ad4a58989cb";
        assert_eq!(
            configuration_hash(&default, pipeline)?.to_hex(),
            "99888731e5c39844aff4a6b019231a0d1a4faae993657df57f3b1e33bf9c130a"
        );
        let mut enabled = default;
        enabled.mmi_development = true;
        assert_ne!(
            configuration_hash(&enabled, pipeline)?,
            configuration_hash(&HistoricalMotionConfig::default(), pipeline)?
        );
        Ok(())
    }
}
