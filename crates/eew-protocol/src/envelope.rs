//! The product envelope: local identity and lifecycle around an opaque payload.
//!
//! The envelope is the local contract. The payload inside it is a scientific
//! product with its own versioned schema, owned by `eew-products`, and this
//! layer never interprets it. That separation is the point: the store, journal,
//! and reducer can be correct about ordering, revision, and lifecycle without
//! knowing what a source revision or an intensity grid means, and a new product
//! kind does not require a new store.

use serde::{Deserialize, Serialize};

use crate::{
    hash::Sha256Hex,
    identity::{IdentityError, OpaqueId, Revision},
    time::ProtocolTimestamp,
};

/// The envelope's own schema version, distinct from any payload's.
pub const PRODUCT_ENVELOPE_SCHEMA_V1: &str = "eew.local-client.product-envelope/1";
/// Current envelope schema. Version 2 adds private monitored-site and
/// site-impact kinds without changing the meaning of any version-1 kind.
pub const PRODUCT_ENVELOPE_SCHEMA: &str = "eew.local-client.product-envelope/2";

/// What a product is.
///
/// Kinds are closed. An unknown kind is not decoded into a plausible neighbour:
/// a client that does not know what a kind means cannot know what showing it
/// would claim.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProductKind {
    ServiceHealth,
    FeedHealth,
    HistoricalSession,
    StationState,
    ChannelState,
    WaveformViewport,
    DetectionObservation,
    PhasePick,
    EventHypothesis,
    SourceRevision,
    RuptureProgress,
    ArrivalField,
    StationGroundMotion,
    GroundMotionGrid,
    IntensityGrid,
    MonitoredSiteState,
    SiteImpact,
    ExperimentalDecision,
    DiagnosticEvent,
}

impl ProductKind {
    const fn is_available_in_version_1(self) -> bool {
        !matches!(self, Self::MonitoredSiteState | Self::SiteImpact)
    }
}

/// Where a product is in its life.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Lifecycle {
    /// Current, and may be revised again.
    Active,
    /// Complete. No further revision is expected.
    Final,
    /// Withdrawn by the producer. The reason is retained.
    Cancelled,
    /// Outlived its expiry. The reason is retained.
    Expired,
}

impl Lifecycle {
    /// Whether this lifecycle still permits a further revision.
    #[must_use]
    pub const fn accepts_revision(self) -> bool {
        matches!(self, Self::Active)
    }

    /// Whether the product should still be presented as current.
    #[must_use]
    pub const fn is_current(self) -> bool {
        matches!(self, Self::Active | Self::Final)
    }
}

/// What a producer did to a product.
///
/// There is deliberately no delete. A product that vanishes without a reason is
/// indistinguishable from a product that was never sent, and an operator
/// looking at a map needs to know whether an alert was withdrawn or the feed
/// died.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    Upsert,
    Finalize,
    Cancel,
    Expire,
}

impl Operation {
    /// The lifecycle this operation must leave the product in.
    #[must_use]
    pub const fn required_lifecycle(self) -> Option<Lifecycle> {
        match self {
            // An upsert may leave a product active; it may not resurrect one.
            Self::Upsert => None,
            Self::Finalize => Some(Lifecycle::Final),
            Self::Cancel => Some(Lifecycle::Cancelled),
            Self::Expire => Some(Lifecycle::Expired),
        }
    }

    /// Whether an envelope lifecycle is compatible with this operation.
    ///
    /// `upsert` may introduce an active product or an already-final external
    /// fact. It may never manufacture a cancellation or expiry for an identity
    /// that did not previously exist.
    #[must_use]
    pub const fn permits_lifecycle(self, lifecycle: Lifecycle) -> bool {
        match self {
            Self::Upsert => matches!(lifecycle, Lifecycle::Active | Lifecycle::Final),
            Self::Finalize => matches!(lifecycle, Lifecycle::Final),
            Self::Cancel => matches!(lifecycle, Lifecycle::Cancelled),
            Self::Expire => matches!(lifecycle, Lifecycle::Expired),
        }
    }
}

/// The build a product came from.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BuildIdentity {
    pub build_id: OpaqueId,
    pub commit_sha: String,
    pub version: String,
    pub target: String,
    pub dirty: bool,
}

/// Which component, from which build and configuration, produced a product.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProducerIdentity {
    pub component: String,
    pub build: BuildIdentity,
    pub configuration_sha256: Sha256Hex,
}

/// What a lineage reference points at.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LineageKind {
    /// A span of retained raw transport capture.
    CaptureSegment,
    /// An entry in the canonical input ledger.
    InputLedger,
    /// An object as the provider published it.
    ProviderObject,
    /// Another product this one was derived from.
    Product,
    /// A model, by its versioned identity.
    Model,
    /// The configuration the producer ran under.
    Configuration,
    /// A diagnostic record.
    Diagnostic,
}

/// One input a product was derived from.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LineageReference {
    pub kind: LineageKind,
    pub id: OpaqueId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<Sha256Hex>,
}

/// How a product's content was canonicalized before it was hashed.
///
/// Named rather than assumed. A digest over JSON means nothing unless both ends
/// agree on key order, number formatting, and whitespace, and two
/// implementations that assume different rules will disagree about identical
/// products without either being able to see why.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CanonicalContent {
    pub canonicalization: String,
    pub sha256: Sha256Hex,
}

/// The canonicalization this protocol version uses.
pub const CANONICALIZATION: &str = "eew.canonical-json/1";

/// Longest accepted status reason.
pub const MAX_STATUS_REASON_BYTES: usize = 512;

/// Wire bounds for build identity text, shared with the canonical schema.
pub const MAX_BUILD_VERSION_BYTES: usize = 64;
pub const MAX_BUILD_TARGET_BYTES: usize = 128;

/// One product, as it travels between backend and client.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProductEnvelope {
    pub schema_version: String,
    pub product_id: OpaqueId,
    pub product_kind: ProductKind,
    /// The payload's own contract, which this layer checks and never parses.
    pub payload_schema_version: String,
    pub revision: Revision,
    pub lifecycle: Lifecycle,
    pub created_utc: ProtocolTimestamp,
    pub effective_utc: ProtocolTimestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expiry_utc: Option<ProtocolTimestamp>,
    pub producer: ProducerIdentity,
    pub lineage: Vec<LineageReference>,
    /// Why this product is cancelled, expired, or superseded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical_content: Option<CanonicalContent>,
    /// The scientific product, opaque here.
    pub payload: serde_json::Value,
}

/// Why an envelope was refused.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum EnvelopeError {
    #[error("envelope schema {observed} is not supported")]
    UnsupportedSchema { observed: String },
    #[error("product kind {kind:?} is not available in envelope schema {schema}")]
    ProductKindUnavailableInSchema { kind: ProductKind, schema: String },
    #[error("expiry {expiry} precedes effective time {effective}")]
    ExpiryBeforeEffective { effective: String, expiry: String },
    #[error("a {lifecycle:?} product must carry a status reason")]
    MissingStatusReason { lifecycle: Lifecycle },
    #[error("status reason is {observed} bytes, over the {maximum} byte limit")]
    StatusReasonTooLong { observed: usize, maximum: usize },
    #[error("canonicalization {observed} is not supported")]
    UnsupportedCanonicalization { observed: String },
    #[error("build commit SHA must be exactly 40 lowercase hexadecimal characters")]
    InvalidCommitSha,
    #[error("build {field} is {observed} bytes, outside 1..={maximum}")]
    InvalidBuildText {
        field: &'static str,
        observed: usize,
        maximum: usize,
    },
    #[error("identity: {0}")]
    Identity(#[from] IdentityError),
}

impl BuildIdentity {
    /// Checks the build fields that JSON Schema constrains beyond their Rust
    /// representation.
    ///
    /// # Errors
    ///
    /// Returns [`EnvelopeError`] when this identity would serialize outside
    /// the canonical local-client schema.
    pub fn validate(&self) -> Result<(), EnvelopeError> {
        if self.commit_sha.len() != 40
            || !self
                .commit_sha
                .bytes()
                .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
        {
            return Err(EnvelopeError::InvalidCommitSha);
        }
        for (field, value, maximum) in [
            ("version", self.version.as_str(), MAX_BUILD_VERSION_BYTES),
            ("target", self.target.as_str(), MAX_BUILD_TARGET_BYTES),
        ] {
            if value.is_empty() || value.len() > maximum {
                return Err(EnvelopeError::InvalidBuildText {
                    field,
                    observed: value.len(),
                    maximum,
                });
            }
        }
        Ok(())
    }
}

impl ProducerIdentity {
    /// Checks the producer fields against their language-neutral wire bounds.
    ///
    /// # Errors
    ///
    /// Returns [`EnvelopeError`] when the component or build identity is not
    /// representable by the canonical schema.
    pub fn validate(&self) -> Result<(), EnvelopeError> {
        OpaqueId::new("producer component", &self.component)?;
        self.build.validate()
    }
}

impl ProductEnvelope {
    /// Checks the invariants an envelope must satisfy on its own.
    ///
    /// Cross-product rules — monotonic revision, kind stability, ordering —
    /// belong to the store, which is the only thing that can see more than one
    /// envelope at a time.
    ///
    /// # Errors
    ///
    /// Returns [`EnvelopeError`] naming the invariant that failed.
    pub fn validate(&self) -> Result<(), EnvelopeError> {
        if !matches!(
            self.schema_version.as_str(),
            PRODUCT_ENVELOPE_SCHEMA_V1 | PRODUCT_ENVELOPE_SCHEMA
        ) {
            return Err(EnvelopeError::UnsupportedSchema {
                observed: self.schema_version.clone(),
            });
        }
        if self.schema_version == PRODUCT_ENVELOPE_SCHEMA_V1
            && !self.product_kind.is_available_in_version_1()
        {
            return Err(EnvelopeError::ProductKindUnavailableInSchema {
                kind: self.product_kind,
                schema: self.schema_version.clone(),
            });
        }
        self.producer.validate()?;
        if let Some(expiry) = self.expiry_utc
            && expiry < self.effective_utc
        {
            return Err(EnvelopeError::ExpiryBeforeEffective {
                effective: self.effective_utc.to_string(),
                expiry: expiry.to_string(),
            });
        }
        // A withdrawal without a reason is the thing this protocol exists to
        // prevent: the product is gone from the current view and nothing
        // explains why.
        if matches!(self.lifecycle, Lifecycle::Cancelled | Lifecycle::Expired)
            && self.status_reason.is_none()
        {
            return Err(EnvelopeError::MissingStatusReason {
                lifecycle: self.lifecycle,
            });
        }
        if let Some(reason) = &self.status_reason
            && reason.len() > MAX_STATUS_REASON_BYTES
        {
            return Err(EnvelopeError::StatusReasonTooLong {
                observed: reason.len(),
                maximum: MAX_STATUS_REASON_BYTES,
            });
        }
        if let Some(content) = &self.canonical_content
            && content.canonicalization != CANONICALIZATION
        {
            return Err(EnvelopeError::UnsupportedCanonicalization {
                observed: content.canonicalization.clone(),
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{BuildIdentity, EnvelopeError, Lifecycle, Operation, ProductKind};
    use crate::OpaqueId;

    #[test]
    fn only_an_active_product_accepts_a_further_revision() {
        assert!(Lifecycle::Active.accepts_revision());
        for terminal in [Lifecycle::Final, Lifecycle::Cancelled, Lifecycle::Expired] {
            assert!(!terminal.accepts_revision(), "{terminal:?} accepted one");
        }
    }

    #[test]
    fn a_cancelled_product_is_retained_but_not_current() {
        assert!(Lifecycle::Active.is_current());
        assert!(Lifecycle::Final.is_current());
        // Not current, and still present: the difference between "withdrawn"
        // and "never happened" is the whole reason there is no delete.
        assert!(!Lifecycle::Cancelled.is_current());
        assert!(!Lifecycle::Expired.is_current());
    }

    #[test]
    fn every_operation_but_upsert_names_the_lifecycle_it_produces() {
        assert_eq!(Operation::Upsert.required_lifecycle(), None);
        assert_eq!(
            Operation::Finalize.required_lifecycle(),
            Some(Lifecycle::Final)
        );
        assert_eq!(
            Operation::Cancel.required_lifecycle(),
            Some(Lifecycle::Cancelled)
        );
        assert_eq!(
            Operation::Expire.required_lifecycle(),
            Some(Lifecycle::Expired)
        );
    }

    #[test]
    fn product_kinds_use_the_schema_spelling() {
        let rendered = serde_json::to_string(&ProductKind::SourceRevision).expect("serializable");
        assert_eq!(rendered, "\"source_revision\"");
        let parsed: ProductKind =
            serde_json::from_str("\"historical_session\"").expect("deserializable");
        assert_eq!(parsed, ProductKind::HistoricalSession);
        // An unknown kind is refused, not mapped onto a neighbour.
        assert!(serde_json::from_str::<ProductKind>("\"tsunami_forecast\"").is_err());
    }

    #[test]
    fn version_one_never_silently_accepts_version_two_site_kinds() {
        assert!(!ProductKind::MonitoredSiteState.is_available_in_version_1());
        assert!(!ProductKind::SiteImpact.is_available_in_version_1());
        for prior in [
            ProductKind::ServiceHealth,
            ProductKind::FeedHealth,
            ProductKind::HistoricalSession,
            ProductKind::StationState,
            ProductKind::ChannelState,
            ProductKind::WaveformViewport,
            ProductKind::DetectionObservation,
            ProductKind::PhasePick,
            ProductKind::EventHypothesis,
            ProductKind::SourceRevision,
            ProductKind::RuptureProgress,
            ProductKind::ArrivalField,
            ProductKind::StationGroundMotion,
            ProductKind::GroundMotionGrid,
            ProductKind::IntensityGrid,
            ProductKind::ExperimentalDecision,
            ProductKind::DiagnosticEvent,
        ] {
            assert!(prior.is_available_in_version_1(), "{prior:?}");
        }
    }

    #[test]
    fn a_build_identity_uses_the_schema_commit_shape() {
        let mut build = BuildIdentity {
            build_id: OpaqueId::new("test", "build.test").expect("valid"),
            commit_sha: "0".repeat(40),
            version: "0.1.0".to_owned(),
            target: "x86_64-pc-windows-msvc".to_owned(),
            dirty: false,
        };
        assert!(build.validate().is_ok());

        build.commit_sha = "unknown".to_owned();
        assert_eq!(build.validate(), Err(EnvelopeError::InvalidCommitSha));
        build.commit_sha = "A".repeat(40);
        assert_eq!(build.validate(), Err(EnvelopeError::InvalidCommitSha));
    }
}
