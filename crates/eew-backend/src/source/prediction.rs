//! Source-child publication; no magnitude conversion, observation update or lease renewal.
mod publication;
pub use publication::{RegionalPredictionReceiver, RegionalPredictionSender};

use super::error;
use crate::{BackendError, scenario::ScheduledProduct};
use eew_core::{Clock, ClockReading};
use eew_domain::{MonotonicTimestamp, UtcTimestamp};
use eew_products::{
    grid::Grid,
    source_prediction::{COEFFICIENT_BITS_SHA256, FIELD_SCHEMA, FieldRequest, MODEL_ID},
    source_v2::{LiveSourceTiming, SourceRevisionV2},
};
use eew_protocol::{
    Lifecycle, LineageKind, Operation, ProductEnvelope, ProductKind, ProtocolTimestamp, Sha256Hex,
};
use sha2::{Digest, Sha256};

pub(super) fn children(
    parent: &ScheduledProduct,
    request: &FieldRequest,
    source: &SourceRevisionV2,
    source_search: &eew_products::grid::Grid,
    intensity_config: Option<&eew_products::source_intensity::FieldConfig>,
) -> Result<Vec<ScheduledProduct>, BackendError> {
    if parent.envelope.payload_schema_version != SourceRevisionV2::SCHEMA
        || serde_json::to_value(source).map_err(error)? != parent.envelope.payload
        || u64::from(source.revision) != parent.envelope.revision.get()
    {
        return Err(error(
            "prediction parent does not match the original source payload",
        ));
    }
    project(parent, request, source, source_search, intensity_config)
}

fn project(
    parent: &ScheduledProduct,
    request: &FieldRequest,
    source: &SourceRevisionV2,
    source_search: &Grid,
    intensity_config: Option<&eew_products::source_intensity::FieldConfig>,
) -> Result<Vec<ScheduledProduct>, BackendError> {
    let config = eew_source::ground_motion::resolve_field_config(request, source, source_search)
        .map_err(error)?;
    let source_hash = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&parent.envelope.payload).map_err(error)?)
    );
    let mut hash = Sha256::new();
    if request.grid.is_some() {
        hash.update(b"eew-source-prediction-consumed-config/1\0");
    } else {
        hash.update(b"eew-source-prediction-model-footprint/1\0");
    }
    hash.update(COEFFICIENT_BITS_SHA256.as_bytes());
    hash.update(serde_json::to_vec(&config).map_err(error)?);
    let config_hash = format!("{:x}", hash.finalize());
    let mut producer = parent.envelope.producer.clone();
    producer.component = "eew-backend/source-prediction-reference".to_owned();
    producer.configuration_sha256 = Sha256Hex::parse(&config_hash).map_err(error)?;
    let mut lineage = crate::scenario::lineage(
        LineageKind::Product,
        &format!("{}:{}", source.product_id, source.revision),
    )?;
    lineage.sha256 = Some(Sha256Hex::parse(&source_hash).map_err(error)?);
    let mut model = crate::scenario::lineage(LineageKind::Model, MODEL_ID)?;
    model.sha256 = Some(Sha256Hex::parse(COEFFICIENT_BITS_SHA256).map_err(error)?);
    let mut output = Vec::new();
    for measure in config.measures() {
        let field = eew_source::ground_motion::predict_field(
            &config,
            source,
            &source_hash,
            &config_hash,
            measure,
        )
        .map_err(error)?;
        let mut envelope = crate::scenario::envelope(
            &producer,
            parent.envelope.created_utc,
            &field.product_id,
            ProductKind::GroundMotionGrid,
            FIELD_SCHEMA,
            parent.envelope.revision,
            parent.envelope.lifecycle,
            vec![lineage.clone(), model.clone()],
            serde_json::to_value(&field).map_err(error)?,
        )?;
        envelope.effective_utc = parent.envelope.effective_utc;
        envelope.expiry_utc = parent.envelope.expiry_utc;
        envelope.status_reason = parent.envelope.status_reason.clone();
        envelope.validate().map_err(error)?;
        let child = ScheduledProduct {
            at_ns: parent.at_ns,
            operation: parent.operation,
            envelope,
        };
        let intensity_child = if let Some(intensity_config) = intensity_config
            && matches!(
                measure,
                eew_products::source_prediction::Measure::Pga
                    | eew_products::source_prediction::Measure::Pgv
            ) {
            Some(intensity_child(&child, field, intensity_config)?)
        } else {
            None
        };
        output.push(child);
        output.extend(intensity_child);
    }
    Ok(output)
}

/// Bounded conditional forecasts over original journal-admitted live source revisions.
pub struct RegionalPrediction {
    request: FieldRequest,
    source_grid: Grid,
    source_configuration_sha256: String,
    original_request_sha256: Sha256Hex,
}

pub struct RegionalPredictionRequest {
    request: FieldRequest,
    original_sha256: Sha256Hex,
}

impl RegionalPredictionRequest {
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, BackendError> {
        let request: FieldRequest = serde_json::from_slice(bytes).map_err(error)?;
        request.validate_parameters().map_err(error)?;
        if let Some(grid) = &request.grid {
            request.on_grid(grid.clone()).validate().map_err(error)?;
        }
        Ok(Self {
            request,
            original_sha256: Sha256Hex::parse(&format!("{:x}", Sha256::digest(bytes)))
                .map_err(error)?,
        })
    }

    pub fn bind(self, source: &super::live::Summary) -> RegionalPrediction {
        RegionalPrediction {
            request: self.request,
            source_grid: source.config.source.fitting.grid.clone(),
            source_configuration_sha256: source.configuration_sha256.clone(),
            original_request_sha256: self.original_sha256,
        }
    }
}

impl RegionalPrediction {
    pub fn products(
        &self,
        envelope: &ProductEnvelope,
        clock: &dyn Clock,
    ) -> Result<Vec<ProductEnvelope>, BackendError> {
        envelope.validate().map_err(error)?;
        let source: SourceRevisionV2 =
            serde_json::from_value(envelope.payload.clone()).map_err(error)?;
        source.validate().map_err(error)?;
        let timing = source
            .live_timing
            .as_ref()
            .ok_or_else(|| error("regional forecast source clock absent"))?;
        if envelope.product_kind != ProductKind::SourceRevision
            || envelope.payload_schema_version != SourceRevisionV2::LIVE_SCHEMA
            || envelope.product_id.as_str() != source.product_id
            || envelope.revision.get() != u64::from(source.revision)
            || envelope.producer.configuration_sha256.to_hex() != self.source_configuration_sha256
            || envelope.created_utc.utc() != timing.published_utc
            || envelope.lifecycle.is_current() != source.lifecycle.may_drive_display()
            || !source.model_hashes.iter().any(|(name, hash)| {
                name == "development-consumed-config/1" && hash == &self.source_configuration_sha256
            })
        {
            return Err(error(
                "regional forecast source identity or configuration differs",
            ));
        }
        let before = clock.now()?;
        if before.monotonic < timing.published_monotonic {
            return Err(error(
                "regional forecast source publication is in the future",
            ));
        }
        let parent_expiry = envelope
            .expiry_utc
            .ok_or_else(|| error("regional forecast source UTC deadline absent"))?;
        let current = envelope.lifecycle.is_current();
        let parent_current_at = |reading: ClockReading| {
            reading.monotonic < timing.expiry_monotonic && reading.utc.utc() < parent_expiry.utc()
        };
        if current && !parent_current_at(before) {
            return Ok(Vec::new());
        }
        let parent = ScheduledProduct {
            at_ns: 0,
            operation: Operation::Upsert,
            envelope: envelope.clone(),
        };
        let products = project(&parent, &self.request, &source, &self.source_grid, None)?;
        let after = clock.now()?;
        if after.monotonic < before.monotonic {
            return Err(error("regional forecast clock regressed"));
        }
        if current && !parent_current_at(after) {
            return Ok(Vec::new());
        }
        let remaining = if current {
            timing.expiry_monotonic.nanos() - after.monotonic.nanos()
        } else {
            0
        };
        let expiry = after
            .utc
            .utc()
            .unix_nanos()
            .checked_add(i64::try_from(remaining).map_err(error)?)
            .ok_or_else(|| error("regional forecast expiry UTC overflow"))?;
        let expiry =
            ProtocolTimestamp::from_utc(UtcTimestamp::from_unix_nanos(expiry).map_err(error)?);
        let expiry = if current {
            expiry.min(parent_expiry)
        } else {
            expiry
        };
        let mut original =
            crate::scenario::lineage(LineageKind::Product, envelope.product_id.as_str())?;
        original.sha256 = Some(
            Sha256Hex::parse(&format!(
                "{:x}",
                Sha256::digest(serde_json::to_vec(envelope).map_err(error)?)
            ))
            .map_err(error)?,
        );
        let mut request = crate::scenario::lineage(
            LineageKind::Configuration,
            "regional-source-prediction-config",
        )?;
        request.sha256 = Some(self.original_request_sha256);
        products
            .into_iter()
            .map(|scheduled| {
                let mut field = scheduled.envelope;
                field.created_utc = ProtocolTimestamp::from_utc(after.utc.utc());
                field.effective_utc = field.created_utc;
                field.expiry_utc = Some(expiry);
                field.lineage.extend([original.clone(), request.clone()]);
                field.validate().map_err(error)?;
                Ok(field)
            })
            .collect()
    }
}

pub fn regional_expiry(product: &ProductEnvelope) -> Result<MonotonicTimestamp, BackendError> {
    if product.product_kind != ProductKind::GroundMotionGrid
        || product.payload_schema_version != FIELD_SCHEMA
    {
        return Err(error("regional forecast lease requires a prediction field"));
    }
    let timing: LiveSourceTiming =
        serde_json::from_value(product.payload["source"]["live_timing"].clone()).map_err(error)?;
    timing.validate().map_err(error)?;
    Ok(timing.expiry_monotonic)
}

/// Withdraw confirmed child heads while retaining their exact prior forecast bodies.
pub fn regional_withdrawals(
    heads: &[ProductEnvelope],
    reading: ClockReading,
    reason: &str,
) -> Result<Vec<ProductEnvelope>, BackendError> {
    heads
        .iter()
        .map(|head| {
            let mut withdrawn = head.clone();
            withdrawn.revision = head
                .revision
                .next()
                .ok_or_else(|| error("regional forecast revision exhausted"))?;
            withdrawn.lifecycle = Lifecycle::Expired;
            withdrawn.created_utc = ProtocolTimestamp::from_utc(reading.utc.utc());
            withdrawn.effective_utc = withdrawn.created_utc;
            withdrawn.expiry_utc = Some(withdrawn.created_utc);
            withdrawn.status_reason = Some(reason.to_owned());
            withdrawn.validate().map_err(error)?;
            Ok(withdrawn)
        })
        .collect()
}

fn intensity_child(
    parent: &ScheduledProduct,
    prediction: eew_products::source_prediction::SourcePredictionField,
    config: &eew_products::source_intensity::FieldConfig,
) -> Result<ScheduledProduct, BackendError> {
    use eew_products::{
        intensity,
        source_intensity::{self, SourceIntensityField},
    };
    let parent_hash = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&parent.envelope.payload).map_err(error)?)
    );
    let mut hash = Sha256::new();
    hash.update(b"eew-source-intensity-consumed-config/1\0");
    hash.update(source_intensity::COMPONENT_COEFFICIENT_BITS_SHA256.as_bytes());
    hash.update(intensity::WORDEN_BILINEAR_COEFFICIENT_BITS_SHA256.as_bytes());
    hash.update(serde_json::to_vec(config).map_err(error)?);
    let config_hash = format!("{:x}", hash.finalize());
    let field = SourceIntensityField::from_prediction(
        prediction,
        parent_hash.clone(),
        config_hash.clone(),
        config.clone(),
    )
    .map_err(error)?;
    let mut producer = parent.envelope.producer.clone();
    producer.component = "eew-backend/source-intensity-reference".to_owned();
    producer.configuration_sha256 = Sha256Hex::parse(&config_hash).map_err(error)?;
    let mut lineage = crate::scenario::lineage(
        LineageKind::Product,
        &format!(
            "{}:{}",
            parent.envelope.product_id,
            parent.envelope.revision.get()
        ),
    )?;
    lineage.sha256 = Some(Sha256Hex::parse(&parent_hash).map_err(error)?);
    let mut models = Vec::new();
    for (id, bits) in [
        (
            source_intensity::COMPONENT_MODEL_ID,
            source_intensity::COMPONENT_COEFFICIENT_BITS_SHA256,
        ),
        (
            intensity::WORDEN_BILINEAR_ID,
            intensity::WORDEN_BILINEAR_COEFFICIENT_BITS_SHA256,
        ),
    ] {
        let mut model = crate::scenario::lineage(LineageKind::Model, id)?;
        model.sha256 = Some(Sha256Hex::parse(bits).map_err(error)?);
        models.push(model);
    }
    let mut references = vec![lineage];
    references.extend(models);
    let mut envelope = crate::scenario::envelope(
        &producer,
        parent.envelope.created_utc,
        &field.product_id,
        ProductKind::GroundMotionGrid,
        source_intensity::FIELD_SCHEMA,
        parent.envelope.revision,
        parent.envelope.lifecycle,
        references,
        serde_json::to_value(&field).map_err(error)?,
    )?;
    envelope.effective_utc = parent.envelope.effective_utc;
    envelope.expiry_utc = parent.envelope.expiry_utc;
    envelope.status_reason = parent.envelope.status_reason.clone();
    envelope.validate().map_err(error)?;
    Ok(ScheduledProduct {
        at_ns: parent.at_ns,
        operation: parent.operation,
        envelope,
    })
}
