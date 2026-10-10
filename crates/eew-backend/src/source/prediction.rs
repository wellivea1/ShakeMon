//! Source-child publication; no magnitude conversion, observation update or lease renewal.
use super::error;
use crate::{BackendError, scenario::ScheduledProduct};
use eew_products::{
    source_prediction::{COEFFICIENT_BITS_SHA256, FIELD_SCHEMA, FieldConfig, MODEL_ID},
    source_v2::SourceRevisionV2,
};
use eew_protocol::{LineageKind, ProductKind, Sha256Hex};
use sha2::{Digest, Sha256};

pub(super) fn children(
    parent: &ScheduledProduct,
    config: &FieldConfig,
    source: &SourceRevisionV2,
) -> Result<Vec<ScheduledProduct>, BackendError> {
    if parent.envelope.payload_schema_version != SourceRevisionV2::SCHEMA
        || serde_json::to_value(source).map_err(error)? != parent.envelope.payload
        || u64::from(source.revision) != parent.envelope.revision.get()
    {
        return Err(error(
            "prediction parent does not match the original source payload",
        ));
    }
    let source_hash = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&parent.envelope.payload).map_err(error)?)
    );
    let mut hash = Sha256::new();
    hash.update(b"eew-source-prediction-consumed-config/1\0");
    hash.update(COEFFICIENT_BITS_SHA256.as_bytes());
    hash.update(serde_json::to_vec(config).map_err(error)?);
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
            config,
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
        output.push(ScheduledProduct {
            at_ns: parent.at_ns,
            operation: parent.operation,
            envelope,
        });
    }
    Ok(output)
}
