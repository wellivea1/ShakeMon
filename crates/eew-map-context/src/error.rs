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
    /// The byte envelope exceeded the caller's pre-parse ceiling.
    #[error("context manifest has {actual} bytes; maximum is {maximum}")]
    ManifestTooLarge {
        /// Exact observed byte count.
        actual: usize,
        /// Configured byte ceiling.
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
    #[error("unsupported context manifest schema `{found}`; supported schema is `{supported}`")]
    UnsupportedSchema {
        /// Version observed in the input.
        found: String,
        /// Version implemented by this reader.
        supported: &'static str,
    },

    /// One field violated a stable validation rule.
    #[error("context manifest field `{field}` {requirement}")]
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

    /// A supposedly stable collection contained a duplicate identity.
    #[error("context manifest field `{field}` contains duplicate value `{value}`")]
    DuplicateValue {
        /// Collection with the duplicate.
        field: &'static str,
        /// Duplicate identity.
        value: String,
    },

    /// A style or other cross-reference named no declared value.
    #[error("context manifest field `{field}` references undeclared value `{value}`")]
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
            Self::ManifestTooLarge { .. } | Self::Json { .. } => {
                ContextAdmissionErrorCategory::Parse
            }
            Self::UnsupportedSchema { .. } => ContextAdmissionErrorCategory::UnsupportedVersion,
            Self::InvalidField { .. }
            | Self::DuplicateValue { .. }
            | Self::MissingReference { .. } => ContextAdmissionErrorCategory::Validation,
            Self::ResourceLimit { .. } => ContextAdmissionErrorCategory::ResourceLimit,
            Self::PackageSizeMismatch { .. } | Self::PackageHashMismatch { .. } => {
                ContextAdmissionErrorCategory::Integrity
            }
            Self::UnsupportedValue { .. } => ContextAdmissionErrorCategory::UnsupportedProfile,
            Self::RightsNotAllowed { .. } => ContextAdmissionErrorCategory::Rights,
        }
    }
}
