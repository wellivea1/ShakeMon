//! Detection records as protocol product envelopes.
//!
//! The last hop of the goal prompt's section 8.1 chain: a candidate and a pick
//! become products the backend can hold and the console's existing ledger can
//! draw, through the same envelope, store and delta path every other product
//! already uses.
//!
//! ## Why the envelope is built here
//!
//! Building it in the backend would mean the backend knew the shape of a
//! detection record, and a second product kind would mean it knew two. Building
//! it here means the crate that produces the record produces its envelope, and
//! the backend stays a store of opaque payloads — which is what
//! [`eew_protocol::ProductEnvelope`] already says it is: "the scientific
//! product, opaque here".
//!
//! ## What the envelope adds that the record does not have
//!
//! Identity that survives revision, and lineage. A detection record names its
//! own candidate and stream; an envelope additionally says which *product* it
//! is, so a later revision of the same candidate replaces it rather than
//! accumulating beside it, and which inputs it came from, so a reader can walk
//! back from a pick on a map to the frame and the capture that produced it.
//!
//! ## What it does not do
//!
//! It does not decide anything. A candidate is a threshold crossing on one
//! station and a pick is a refined arrival on one station; neither is an event,
//! and the lifecycle here is always [`Lifecycle::Active`] because nothing in
//! this crate can retire a detection. Cancellation and expiry belong to an
//! event lifecycle that does not exist yet.

use eew_detect::{candidate::DetectionCandidate, pick::PhasePick};
use eew_protocol::{
    Lifecycle, LineageKind, LineageReference, PRODUCT_ENVELOPE_SCHEMA, ProducerIdentity,
    ProductEnvelope, ProductKind, ProtocolTimestamp, Revision,
};

use crate::StationError;

/// The product identity a candidate keeps across revisions.
///
/// Derived from the candidate's own identity rather than from a counter, so the
/// same crossing observed twice is the same product and a re-run is idempotent.
#[must_use]
pub fn candidate_product_id(candidate: &DetectionCandidate) -> String {
    format!("detection.{}", candidate.candidate_id)
}

/// The product identity a pick keeps across revisions.
#[must_use]
pub fn pick_product_id(pick: &PhasePick) -> String {
    format!("pick.{}", pick.pick_id)
}

/// Wraps one detection candidate.
///
/// # Errors
///
/// Returns [`StationError`] when the identity is not a legal opaque id or the
/// record cannot be serialized.
pub fn candidate_envelope(
    producer: &ProducerIdentity,
    created_utc: ProtocolTimestamp,
    revision: Revision,
    candidate: &DetectionCandidate,
) -> Result<ProductEnvelope, StationError> {
    let lineage = vec![
        reference(LineageKind::InputLedger, &candidate.stream.canonical_source)?,
        // The frame the samples came through, when the record knows it. A pick
        // on a map is only traceable if this hop is present.
        match candidate.lineage.source_reference.as_deref() {
            Some(source) => reference(LineageKind::InputLedger, source)?,
            None => reference(LineageKind::InputLedger, "source.unrecorded")?,
        },
    ];
    build(
        producer,
        created_utc,
        ProtocolTimestamp::from_utc(candidate.first_crossing_utc),
        &candidate_product_id(candidate),
        ProductKind::DetectionObservation,
        &candidate.schema_version,
        revision,
        lineage,
        serde_json::to_value(candidate).map_err(|error| StationError::IdentitySerialization {
            message: error.to_string(),
        })?,
    )
}

/// Wraps one phase pick, with the candidate it refines in its lineage.
///
/// # Errors
///
/// Returns [`StationError`] when the identity is not a legal opaque id or the
/// record cannot be serialized.
pub fn pick_envelope(
    producer: &ProducerIdentity,
    created_utc: ProtocolTimestamp,
    revision: Revision,
    pick: &PhasePick,
) -> Result<ProductEnvelope, StationError> {
    // The candidate is named as lineage rather than only inside the payload,
    // so a consumer walking the product graph reaches it without parsing a
    // payload the protocol layer treats as opaque.
    let lineage = vec![reference(
        LineageKind::Product,
        &format!("detection.{}", pick.candidate_id),
    )?];
    build(
        producer,
        created_utc,
        ProtocolTimestamp::from_utc(pick.onset_utc),
        &pick_product_id(pick),
        ProductKind::PhasePick,
        &pick.schema_version,
        revision,
        lineage,
        serde_json::to_value(pick).map_err(|error| StationError::IdentitySerialization {
            message: error.to_string(),
        })?,
    )
}

fn reference(kind: LineageKind, id: &str) -> Result<LineageReference, StationError> {
    Ok(LineageReference {
        kind,
        id: eew_protocol::OpaqueId::new("lineage.id", id).map_err(|error| {
            StationError::IdentitySerialization {
                message: error.to_string(),
            }
        })?,
        sha256: None,
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "an envelope has this many required fields; a builder would hide which"
)]
fn build(
    producer: &ProducerIdentity,
    created_utc: ProtocolTimestamp,
    effective_utc: ProtocolTimestamp,
    product_id: &str,
    product_kind: ProductKind,
    payload_schema_version: &str,
    revision: Revision,
    lineage: Vec<LineageReference>,
    payload: serde_json::Value,
) -> Result<ProductEnvelope, StationError> {
    Ok(ProductEnvelope {
        schema_version: PRODUCT_ENVELOPE_SCHEMA.to_owned(),
        product_id: eew_protocol::OpaqueId::new("product_id", product_id).map_err(|error| {
            StationError::IdentitySerialization {
                message: error.to_string(),
            }
        })?,
        product_kind,
        payload_schema_version: payload_schema_version.to_owned(),
        revision,
        // Always active. Nothing in this crate can retire a detection:
        // cancellation and expiry belong to an event lifecycle that does not
        // exist yet, and a lifecycle field set from nowhere would imply one.
        lifecycle: Lifecycle::Active,
        created_utc,
        effective_utc,
        expiry_utc: None,
        producer: producer.clone(),
        lineage,
        status_reason: None,
        canonical_content: None,
        payload,
    })
}
