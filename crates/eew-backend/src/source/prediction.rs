//! Source-child publication; no magnitude conversion, observation update or lease renewal.
use super::error;
use crate::{BackendError, scenario::ScheduledProduct};
use eew_products::{
    source_prediction::{COEFFICIENT_BITS_SHA256, FIELD_SCHEMA, FieldRequest, MODEL_ID},
    source_v2::SourceRevisionV2,
};
use eew_protocol::{LineageKind, ProductKind, Sha256Hex};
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
