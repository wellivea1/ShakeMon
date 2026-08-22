use thiserror::Error;

/// Stable high-level classification for context-admission diagnostics.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ContextAdmissionErrorCategory {
    /// The input was not valid bounded JSON for the declared schema.
    Parse,
    /// The manifest schema is not implemented by this reader.
    UnsupportedVersion,
    /// A field or cross-field invariant was invalid.
    Validation,
    /// A declared or configured resource ceiling was exceeded.
    ResourceLimit,
    /// Actual immutable package bytes disagreed with their admitted identity.
    Integrity,
    /// The format, style, CRS, access, or encoding profile was not admitted.
    UnsupportedProfile,
    /// Redistribution or cache rights were not explicitly allowed.
    Rights,
}

impl ContextAdmissionErrorCategory {
    /// Stable machine-readable category name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Parse => "parse",
            Self::UnsupportedVersion => "unsupported_version",
            Self::Validation => "validation",
            Self::ResourceLimit => "resource_limit",
            Self::Integrity => "integrity",
            Self::UnsupportedProfile => "unsupported_profile",
            Self::Rights => "rights",
        }
    }
}

/// Typed failure returned before cartographic context can be trusted.
#[derive(Debug, Error)]
pub enum ContextAdmissionError {
    /// A source-inventory byte envelope exceeded the pre-parse ceiling.
    #[error("context source inventory has {actual} bytes; maximum is {maximum}")]
    SourceInventoryTooLarge {
        /// Exact observed byte count.
        actual: usize,
        /// Configured byte ceiling.
        maximum: usize,
    },

    /// The byte envelope exceeded the caller's pre-parse ceiling.
    #[error("context manifest has {actual} bytes; maximum is {maximum}")]
    ManifestTooLarge {
        /// Exact observed byte count.
        actual: usize,
        /// Configured byte ceiling.
        maximum: usize,
    },

    /// An immutable style definition exceeded the format-independent ceiling.
    #[error("context style has {actual} bytes; maximum is {maximum}")]
    StyleTooLarge {
        /// Exact observed byte count.
        actual: usize,
        /// Hard byte ceiling.
        maximum: usize,
    },

    /// JSON parsing failed at the untrusted reader boundary.
    #[error("could not parse {stage}: {source}")]
    Json {
        /// Version probe or complete manifest.
        stage: &'static str,
        /// Original parser error.
        #[source]
        source: serde_json::Error,
    },

    /// The manifest named a schema this reader does not implement.
    #[error("unsupported context schema `{found}`; supported schema is `{supported}`")]
    UnsupportedSchema {
        /// Version observed in the input.
        found: String,
        /// Version implemented by this reader.
        supported: &'static str,
    },

    /// One field violated a stable validation rule.
    #[error("context field `{field}` {requirement}")]
    InvalidField {
        /// Stable dotted field name.
        field: &'static str,
        /// Required property.
        requirement: &'static str,
    },

    /// One declared value is not supported by the selected policy.
    #[error("unsupported `{field}` value `{observed}`; supported value is `{supported}`")]
    UnsupportedValue {
        /// Stable dotted field name.
        field: &'static str,
        /// Untrusted value that was rejected.
        observed: String,
        /// Exact value admitted by this reader or policy.
        supported: String,
    },

    /// A count or byte declaration exceeded the configured ceiling.
    #[error("context resource `{resource}` declares {declared}; maximum is {maximum}")]
    ResourceLimit {
        /// Stable resource name.
        resource: &'static str,
        /// Manifest or policy value that exceeded the ceiling.
        declared: u64,
        /// Configured or hard maximum.
        maximum: u64,
    },

    /// Actual package length disagreed with the admitted manifest.
    #[error("context package has {observed} bytes; manifest declares {expected}")]
    PackageSizeMismatch {
        /// Exact admitted size.
        expected: u64,
        /// Exact observed size.
        observed: u64,
    },

    /// Actual package hash disagreed with the admitted manifest.
    #[error("context package SHA-256 mismatch: expected {expected}, observed {observed}")]
    PackageHashMismatch {
        /// Admitted lower-case SHA-256.
        expected: String,
        /// Observed lower-case SHA-256.
        observed: String,
    },

    /// Actual style bytes disagreed with the admitted definition hash.
    #[error("context style SHA-256 mismatch: expected {expected}, observed {observed}")]
    StyleHashMismatch {
        /// Admitted lower-case SHA-256.
        expected: String,
        /// Observed lower-case SHA-256.
        observed: String,
    },

    /// The caller did not supply every and only the admitted source artifacts.
    #[error("context source artifact count mismatch: expected {expected}, observed {observed}")]
    SourceArtifactCountMismatch {
        /// Number of artifacts declared by the inventory.
        expected: usize,
        /// Number of artifacts supplied to verification.
        observed: usize,
    },

    /// One admitted source artifact was absent from the supplied snapshot.
    #[error("missing context source artifact `{id}`")]
    MissingSourceArtifact {
        /// Stable artifact identity.
        id: String,
    },

    /// The supplied snapshot contained an artifact the inventory did not admit.
    #[error("unexpected context source artifact `{id}`")]
    UnexpectedSourceArtifact {
        /// Stable artifact identity.
        id: String,
    },

    /// A supplied artifact path disagreed with the admitted portable path.
    #[error(
        "context source artifact `{id}` path mismatch: expected `{expected}`, observed `{observed}`"
    )]
    SourceArtifactPathMismatch {
        /// Stable artifact identity.
        id: String,
        /// Admitted relative path.
        expected: String,
        /// Supplied relative path.
        observed: String,
    },

    /// Actual source-artifact length disagreed with the admitted inventory.
    #[error("context source artifact `{id}` has {observed} bytes; inventory declares {expected}")]
    SourceArtifactSizeMismatch {
        /// Stable artifact identity.
        id: String,
        /// Exact admitted size.
        expected: u64,
        /// Exact observed size.
        observed: u64,
    },

    /// Actual source-artifact hash disagreed with the admitted inventory.
    #[error(
        "context source artifact `{id}` SHA-256 mismatch: expected {expected}, observed {observed}"
    )]
    SourceArtifactHashMismatch {
        /// Stable artifact identity.
        id: String,
        /// Admitted lower-case SHA-256.
        expected: String,
        /// Observed lower-case SHA-256.
        observed: String,
    },

    /// Exact inventory JSON bytes disagreed with the caller's pinned identity.
    #[error("context source inventory SHA-256 mismatch: expected {expected}, observed {observed}")]
    SourceInventoryHashMismatch {
        /// Caller-pinned lower-case SHA-256.
        expected: String,
        /// Observed lower-case SHA-256.
        observed: String,
    },

    /// The complete framed source snapshot disagreed with the pinned identity.
    #[error("context source snapshot SHA-256 mismatch: expected {expected}, observed {observed}")]
    SourceSnapshotHashMismatch {
        /// Pinned lower-case SHA-256.
        expected: String,
        /// Observed lower-case SHA-256.
        observed: String,
    },

    /// A supposedly stable collection contained a duplicate identity.
    #[error("context field `{field}` contains duplicate value `{value}`")]
    DuplicateValue {
        /// Collection with the duplicate.
        field: &'static str,
        /// Duplicate identity.
        value: String,
    },

    /// A style or other cross-reference named no declared value.
    #[error("context field `{field}` references undeclared value `{value}`")]
    MissingReference {
        /// Cross-reference field.
        field: &'static str,
        /// Missing identity.
        value: String,
    },

    /// Bundling or local caching lacks an explicit permission state.
    #[error(
        "context rights field `{field}` is `{observed}`; bundled offline admission requires `allowed`"
    )]
    RightsNotAllowed {
        /// Redistribution or cache field.
        field: &'static str,
        /// Disallowed or unresolved disposition.
        observed: String,
    },
}

impl ContextAdmissionError {
    /// Returns a stable diagnostic category.
    #[must_use]
    pub const fn category(&self) -> ContextAdmissionErrorCategory {
        match self {
            Self::SourceInventoryTooLarge { .. }
            | Self::ManifestTooLarge { .. }
            | Self::StyleTooLarge { .. }
            | Self::Json { .. } => ContextAdmissionErrorCategory::Parse,
            Self::UnsupportedSchema { .. } => ContextAdmissionErrorCategory::UnsupportedVersion,
            Self::InvalidField { .. }
            | Self::DuplicateValue { .. }
            | Self::MissingReference { .. } => ContextAdmissionErrorCategory::Validation,
            Self::ResourceLimit { .. } => ContextAdmissionErrorCategory::ResourceLimit,
            Self::PackageSizeMismatch { .. }
            | Self::PackageHashMismatch { .. }
            | Self::StyleHashMismatch { .. }
            | Self::SourceArtifactCountMismatch { .. }
            | Self::MissingSourceArtifact { .. }
            | Self::UnexpectedSourceArtifact { .. }
            | Self::SourceArtifactPathMismatch { .. }
            | Self::SourceArtifactSizeMismatch { .. }
            | Self::SourceArtifactHashMismatch { .. }
            | Self::SourceInventoryHashMismatch { .. }
            | Self::SourceSnapshotHashMismatch { .. } => ContextAdmissionErrorCategory::Integrity,
            Self::UnsupportedValue { .. } => ContextAdmissionErrorCategory::UnsupportedProfile,
            Self::RightsNotAllowed { .. } => ContextAdmissionErrorCategory::Rights,
        }
    }
}
