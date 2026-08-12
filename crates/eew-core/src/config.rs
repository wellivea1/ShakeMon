use std::{
    env, fs,
    path::{Component, Path, PathBuf},
};

use serde::Deserialize;
use thiserror::Error;

use eew_capture::MAX_CAPTURE_PAYLOAD_BYTES;

const CONFIG_SCHEMA_VERSION: u16 = 1;

/// Largest channel slot count accepted by configuration and direct construction.
pub const MAX_CHANNEL_CAPACITY: usize = 4_096;

/// Maximum payload bytes representable by every slot in the capture queue (256 MiB).
pub const MAX_QUEUED_PAYLOAD_BYTES: usize = 256 * 1024 * 1024;

/// Strict application configuration before validation and path resolution.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppConfig {
    schema_version: u16,
    runtime: RuntimeConfig,
    capture: CaptureConfig,
    provider: ProviderConfig,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RuntimeConfig {
    channel_capacity: usize,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CaptureConfig {
    max_payload_bytes: usize,
    data_directory: DataDirectoryConfig,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum DataDirectoryConfig {
    PlatformData { relative: PathBuf },
    Absolute { path: PathBuf },
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProviderConfig {
    enabled: bool,
}

/// Explicit environment needed to resolve and validate paths deterministically.
#[derive(Clone, Debug)]
pub struct ConfigValidationContext {
    repository_root: Option<PathBuf>,
    platform_data_root: PathBuf,
}

impl ConfigValidationContext {
    /// Constructs a validation context for tests or an application boundary.
    #[must_use]
    pub fn new(repository_root: Option<PathBuf>, platform_data_root: PathBuf) -> Self {
        Self {
            repository_root,
            platform_data_root,
        }
    }

    /// Uses the host's platform data location and an optional discovered repository.
    pub fn from_process(repository_root: Option<PathBuf>) -> Result<Self, ConfigError> {
        Ok(Self {
            repository_root,
            platform_data_root: platform_data_root()?,
        })
    }
}

/// Validated runtime values with a resolved absolute capture directory.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ValidatedConfig {
    channel_capacity: usize,
    max_payload_bytes: usize,
    queued_payload_capacity_bytes: usize,
    capture_directory: PathBuf,
}

impl ValidatedConfig {
    /// Loads strict TOML and validates every field relevant to this milestone.
    pub fn load(path: &Path, context: &ConfigValidationContext) -> Result<Self, ConfigError> {
        let text = fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.to_path_buf(),
            source,
        })?;
        let raw: AppConfig = toml::from_str(&text).map_err(|source| ConfigError::Parse {
            path: path.to_path_buf(),
            source,
        })?;
        Self::validate(raw, context)
    }

    /// Validates a parsed configuration using an explicit path context.
    pub fn validate(
        raw: AppConfig,
        context: &ConfigValidationContext,
    ) -> Result<Self, ConfigError> {
        if raw.schema_version != CONFIG_SCHEMA_VERSION {
            return Err(ConfigError::field(
                "schema_version",
                format!(
                    "unsupported version {}; expected {CONFIG_SCHEMA_VERSION}",
                    raw.schema_version
                ),
            ));
        }
        if !(1..=MAX_CHANNEL_CAPACITY).contains(&raw.runtime.channel_capacity) {
            return Err(ConfigError::field(
                "runtime.channel_capacity",
                format!("must be between 1 and {MAX_CHANNEL_CAPACITY}"),
            ));
        }
        if !(1..=MAX_CAPTURE_PAYLOAD_BYTES).contains(&raw.capture.max_payload_bytes) {
            return Err(ConfigError::field(
                "capture.max_payload_bytes",
                format!("must be between 1 and {MAX_CAPTURE_PAYLOAD_BYTES}"),
            ));
        }
        let queued_payload_capacity_bytes = raw
            .runtime
            .channel_capacity
            .checked_mul(raw.capture.max_payload_bytes)
            .ok_or_else(|| {
                ConfigError::field(
                    "runtime.channel_capacity * capture.max_payload_bytes",
                    "product cannot be represented on this platform",
                )
            })?;
        if queued_payload_capacity_bytes > MAX_QUEUED_PAYLOAD_BYTES {
            return Err(ConfigError::field(
                "runtime.channel_capacity * capture.max_payload_bytes",
                format!(
                    "product is {queued_payload_capacity_bytes} bytes; must not exceed {MAX_QUEUED_PAYLOAD_BYTES} bytes"
                ),
            ));
        }
        if raw.provider.enabled {
            return Err(ConfigError::field(
                "provider.enabled",
                "must remain false; this milestone has no authorized real-provider adapter",
            ));
        }
        let capture_directory = match raw.capture.data_directory {
            DataDirectoryConfig::PlatformData { relative } => {
                validate_relative_path("capture.data_directory.relative", &relative)?;
                normalize_path(&context.platform_data_root.join(relative))?
            }
            DataDirectoryConfig::Absolute { path } => {
                if !path.is_absolute() {
                    return Err(ConfigError::field(
                        "capture.data_directory.path",
                        "must be absolute when kind is `absolute`",
                    ));
                }
                normalize_path(&path)?
            }
        };
        if let Some(repository_root) = &context.repository_root {
            let repository_root = normalize_path(repository_root)?;
            if path_is_within(&capture_directory, &repository_root) {
                return Err(ConfigError::field(
                    "capture.data_directory",
                    format!(
                        "resolved path `{}` is inside Git worktree `{}`",
                        capture_directory.display(),
                        repository_root.display()
                    ),
                ));
            }
        }
        Ok(Self {
            channel_capacity: raw.runtime.channel_capacity,
            max_payload_bytes: raw.capture.max_payload_bytes,
            queued_payload_capacity_bytes,
            capture_directory,
        })
    }

    /// Returns the exact bounded channel capacity.
    #[must_use]
    pub const fn channel_capacity(&self) -> usize {
        self.channel_capacity
    }

    /// Returns the maximum accepted transport payload size.
    #[must_use]
    pub const fn max_payload_bytes(&self) -> usize {
        self.max_payload_bytes
    }

    /// Returns the maximum payload bytes represented by all configured queue slots.
    #[must_use]
    pub const fn queued_payload_capacity_bytes(&self) -> usize {
        self.queued_payload_capacity_bytes
    }

    /// Returns the resolved capture directory.
    #[must_use]
    pub fn capture_directory(&self) -> &Path {
        &self.capture_directory
    }

    /// Applies an explicit command-line capture directory through the same
    /// repository-containment checks as TOML configuration.
    pub fn with_capture_directory_override(
        mut self,
        path: &Path,
        context: &ConfigValidationContext,
    ) -> Result<Self, ConfigError> {
        let resolved = normalize_path(path)?;
        if let Some(repository_root) = &context.repository_root {
            let repository_root = normalize_path(repository_root)?;
            if path_is_within(&resolved, &repository_root) {
                return Err(ConfigError::field(
                    "capture.data_directory",
                    format!(
                        "resolved override `{}` is inside Git worktree `{}`",
                        resolved.display(),
                        repository_root.display()
                    ),
                ));
            }
        }
        self.capture_directory = resolved;
        Ok(self)
    }
}

/// Strict configuration loading and validation failures.
#[derive(Debug, Error)]
pub enum ConfigError {
    /// Configuration file I/O failed.
    #[error("could not read configuration `{path}`: {source}")]
    Read {
        /// Configuration path.
        path: PathBuf,
        /// Original I/O error.
        #[source]
        source: std::io::Error,
    },
    /// TOML syntax, type, or unknown-field validation failed.
    #[error("could not parse configuration `{path}`: {source}")]
    Parse {
        /// Configuration path.
        path: PathBuf,
        /// Original TOML error, including line/column and field name.
        #[source]
        source: toml::de::Error,
    },
    /// A specific typed field violated a milestone invariant.
    #[error("invalid configuration field `{field}`: {message}")]
    Validation {
        /// Stable dotted field path.
        field: &'static str,
        /// Context without secret values.
        message: String,
    },
    /// The host platform data directory could not be located.
    #[error("could not resolve a platform data directory: {message}")]
    PlatformData { message: &'static str },
}

impl ConfigError {
    fn field(field: &'static str, message: impl Into<String>) -> Self {
        Self::Validation {
            field,
            message: message.into(),
        }
    }
}

/// Walks ancestors to find the nearest `.git` worktree marker.
#[must_use]
pub fn find_repository_root(start: &Path) -> Option<PathBuf> {
    let mut candidate = Some(start);
    while let Some(path) = candidate {
        if path.join(".git").exists() {
            return Some(path.to_path_buf());
        }
        candidate = path.parent();
    }
    None
}

fn platform_data_root() -> Result<PathBuf, ConfigError> {
    #[cfg(target_os = "windows")]
    {
        env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .ok_or(ConfigError::PlatformData {
                message: "LOCALAPPDATA is not set",
            })
    }
    #[cfg(target_os = "macos")]
    {
        env::var_os("HOME")
            .map(PathBuf::from)
            .map(|path| path.join("Library").join("Application Support"))
            .ok_or(ConfigError::PlatformData {
                message: "HOME is not set",
            })
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(path) = env::var_os("XDG_DATA_HOME") {
            return Ok(PathBuf::from(path));
        }
        env::var_os("HOME")
            .map(PathBuf::from)
            .map(|path| path.join(".local").join("share"))
            .ok_or(ConfigError::PlatformData {
                message: "neither XDG_DATA_HOME nor HOME is set",
            })
    }
    #[cfg(not(any(unix, target_os = "windows")))]
    {
        Err(ConfigError::PlatformData {
            message: "this target has no configured platform data strategy",
        })
    }
}

fn validate_relative_path(field: &'static str, path: &Path) -> Result<(), ConfigError> {
    if path.as_os_str().is_empty() || path.is_absolute() {
        return Err(ConfigError::field(
            field,
            "must be a non-empty relative path",
        ));
    }
    if path.components().any(|component| {
        matches!(
            component,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    }) {
        return Err(ConfigError::field(
            field,
            "must not contain a parent, root, or platform prefix component",
        ));
    }
    Ok(())
}

fn normalize_path(path: &Path) -> Result<PathBuf, ConfigError> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        env::current_dir()
            .map_err(|source| ConfigError::Read {
                path: path.to_path_buf(),
                source,
            })?
            .join(path)
    };
    let mut normalized = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() {
                    return Err(ConfigError::field(
                        "capture.data_directory",
                        "path traverses above its filesystem root",
                    ));
                }
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    Ok(normalized)
}

#[cfg(target_os = "windows")]
fn path_is_within(path: &Path, root: &Path) -> bool {
    let path = path.to_string_lossy().to_lowercase();
    let root = root.to_string_lossy().to_lowercase();
    path == root || path.starts_with(&format!("{root}\\"))
}

#[cfg(not(target_os = "windows"))]
fn path_is_within(path: &Path, root: &Path) -> bool {
    path.starts_with(root)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{AppConfig, ConfigValidationContext, MAX_QUEUED_PAYLOAD_BYTES, ValidatedConfig};

    fn context() -> ConfigValidationContext {
        ConfigValidationContext::new(
            Some(PathBuf::from("C:/workspace")),
            PathBuf::from("C:/platform-data"),
        )
    }

    #[test]
    fn conservative_config_is_valid() -> Result<(), Box<dyn std::error::Error>> {
        let raw: AppConfig = toml::from_str(
            r#"
                schema_version = 1
                [runtime]
                channel_capacity = 8
                [capture]
                max_payload_bytes = 1024
                [capture.data_directory]
                kind = "platform_data"
                relative = "experimental-eew/capture"
                [provider]
                enabled = false
            "#,
        )?;
        let validated = ValidatedConfig::validate(raw, &context())?;
        assert_eq!(validated.channel_capacity(), 8);
        assert_eq!(validated.max_payload_bytes(), 1024);
        assert_eq!(validated.queued_payload_capacity_bytes(), 8 * 1024);
        Ok(())
    }

    #[test]
    fn queued_payload_admission_boundary_is_enforced() -> Result<(), Box<dyn std::error::Error>> {
        let boundary: AppConfig = toml::from_str(
            r#"
                schema_version = 1
                [runtime]
                channel_capacity = 16
                [capture]
                max_payload_bytes = 16777216
                [capture.data_directory]
                kind = "platform_data"
                relative = "experimental-eew/capture"
                [provider]
                enabled = false
            "#,
        )?;
        let validated = ValidatedConfig::validate(boundary, &context())?;
        assert_eq!(
            validated.queued_payload_capacity_bytes(),
            MAX_QUEUED_PAYLOAD_BYTES
        );

        let over_budget: AppConfig = toml::from_str(
            r#"
                schema_version = 1
                [runtime]
                channel_capacity = 17
                [capture]
                max_payload_bytes = 16777216
                [capture.data_directory]
                kind = "platform_data"
                relative = "experimental-eew/capture"
                [provider]
                enabled = false
            "#,
        )?;
        let error = ValidatedConfig::validate(over_budget, &context())
            .expect_err("queue payload product above 256 MiB must be rejected");
        assert!(
            error
                .to_string()
                .contains("runtime.channel_capacity * capture.max_payload_bytes")
        );
        Ok(())
    }

    #[test]
    fn unknown_fields_are_rejected() {
        let parsed = toml::from_str::<AppConfig>(
            r#"
                schema_version = 1
                unexpected = true
                [runtime]
                channel_capacity = 8
                [capture]
                max_payload_bytes = 1024
                [capture.data_directory]
                kind = "platform_data"
                relative = "experimental-eew/capture"
                [provider]
                enabled = false
            "#,
        );
        assert!(parsed.is_err());
    }

    #[test]
    fn provider_enablement_is_field_specific() -> Result<(), Box<dyn std::error::Error>> {
        let raw: AppConfig = toml::from_str(
            r#"
                schema_version = 1
                [runtime]
                channel_capacity = 8
                [capture]
                max_payload_bytes = 1024
                [capture.data_directory]
                kind = "platform_data"
                relative = "experimental-eew/capture"
                [provider]
                enabled = true
            "#,
        )?;
        let error = ValidatedConfig::validate(raw, &context())
            .expect_err("real provider must remain disabled");
        assert!(error.to_string().contains("provider.enabled"));
        Ok(())
    }

    #[test]
    fn capture_inside_repository_is_rejected() -> Result<(), Box<dyn std::error::Error>> {
        let raw: AppConfig = toml::from_str(
            r#"
                schema_version = 1
                [runtime]
                channel_capacity = 8
                [capture]
                max_payload_bytes = 1024
                [capture.data_directory]
                kind = "absolute"
                path = "C:/workspace/local-capture"
                [provider]
                enabled = false
            "#,
        )?;
        assert!(ValidatedConfig::validate(raw, &context()).is_err());
        Ok(())
    }
}
