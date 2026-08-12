use std::{fmt, str::FromStr};

use serde::Serialize;

use crate::DomainError;

/// A small semantic version used for internal format identifiers.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
pub struct FormatVersion {
    major: u16,
    minor: u16,
}

impl FormatVersion {
    /// Constructs a version from explicit components.
    #[must_use]
    pub const fn new(major: u16, minor: u16) -> Self {
        Self { major, minor }
    }

    /// Returns the major component.
    #[must_use]
    pub const fn major(self) -> u16 {
        self.major
    }

    /// Returns the minor component.
    #[must_use]
    pub const fn minor(self) -> u16 {
        self.minor
    }
}

impl FromStr for FormatVersion {
    type Err = DomainError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let mut parts = value.split('.');
        let major = parts.next();
        let minor = parts.next();
        if parts.next().is_some() {
            return Err(DomainError::InvalidVersion {
                value: value.to_owned(),
            });
        }
        match (major, minor) {
            (Some(major), Some(minor)) if !major.is_empty() && !minor.is_empty() => {
                let major = major
                    .parse::<u16>()
                    .map_err(|_| DomainError::InvalidVersion {
                        value: value.to_owned(),
                    })?;
                let minor = minor
                    .parse::<u16>()
                    .map_err(|_| DomainError::InvalidVersion {
                        value: value.to_owned(),
                    })?;
                Ok(Self { major, minor })
            }
            _ => Err(DomainError::InvalidVersion {
                value: value.to_owned(),
            }),
        }
    }
}

impl fmt::Display for FormatVersion {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}.{}", self.major, self.minor)
    }
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use super::FormatVersion;

    #[test]
    fn version_parsing_is_strict() {
        assert_eq!(FormatVersion::from_str("1.0"), Ok(FormatVersion::new(1, 0)));
        assert!(FormatVersion::from_str("1").is_err());
        assert!(FormatVersion::from_str("1.0.0").is_err());
        assert!(FormatVersion::from_str("-1.0").is_err());
    }
}
