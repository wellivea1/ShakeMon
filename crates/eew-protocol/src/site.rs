//! Language-neutral private monitored-site contracts.
//!
//! These types describe backend configuration carried over the local protocol.
//! They are deliberately separate from station and scientific product types: a
//! coordinate entered by a user is not a sensor and is not evidence.

use serde::{Deserialize, Serialize};

use crate::{OpaqueId, ProtocolTimestamp, Revision};

/// Payload schema for one current monitored-site projection.
pub const MONITORED_SITE_STATE_SCHEMA: &str = "eew.local-client.monitored-site-state/1";

/// Language-neutral character and UTF-8 byte ceilings for a display label.
pub const MAX_SITE_LABEL_CHARACTERS: usize = 128;
pub const MAX_SITE_LABEL_BYTES: usize = MAX_SITE_LABEL_CHARACTERS * 4;
/// Language-neutral character and UTF-8 byte ceilings for a source-provider
/// label.
pub const MAX_LOCATION_PROVIDER_CHARACTERS: usize = 128;
pub const MAX_LOCATION_PROVIDER_BYTES: usize = MAX_LOCATION_PROVIDER_CHARACTERS * 4;
/// Largest site count representable by the current canonical protocol schema.
pub const MAX_PROTOCOL_MONITORED_SITES: u32 = 1_024;
/// Largest admitted horizontal uncertainty radius.
pub const MAX_HORIZONTAL_UNCERTAINTY_METRES: f64 = 1_000_000.0;
/// Elevation range intentionally wider than terrestrial observations while
/// still refusing accidental unit or sentinel values.
pub const MIN_ELEVATION_METRES: f64 = -12_000.0;
pub const MAX_ELEVATION_METRES: f64 = 100_000.0;

/// Where a private coordinate came from.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocationSource {
    Manual,
    MapClick,
    Imported,
    OperatingSystem,
    Geocoder,
    Demo,
}

/// Whether a site survives a daemon restart.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SitePersistencePolicy {
    SessionOnly,
    LocalFile,
}

/// The privacy boundary applied to a site.
///
/// Only the local exact policy is admitted in GIS-2. Adding cloud or external
/// sharing requires a separate consent, threat, and protocol decision.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SitePrivacyPolicy {
    PrivateLocalExact,
}

/// User-entered replacement content for one monitored site.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MonitoredSiteDraft {
    pub label: String,
    pub latitude_degrees: f64,
    pub longitude_degrees: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elevation_metres: Option<f64>,
    pub horizontal_uncertainty_metres: f64,
    pub location_source: LocationSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location_provider: Option<String>,
    pub acquired_utc: ProtocolTimestamp,
    pub persistence: SitePersistencePolicy,
    pub privacy: SitePrivacyPolicy,
    pub active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_decision_profile_id: Option<OpaqueId>,
}

/// Full optimistic-concurrency replacement of an existing site.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplaceMonitoredSite {
    pub site_id: OpaqueId,
    pub expected_revision: Revision,
    pub replacement: MonitoredSiteDraft,
}

/// Optimistic-concurrency deletion of an existing site.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeleteMonitoredSite {
    pub site_id: OpaqueId,
    pub expected_revision: Revision,
}

/// Backend-owned current configuration for one private site.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MonitoredSite {
    pub schema_version: String,
    pub site_id: OpaqueId,
    pub revision: Revision,
    pub label: String,
    pub latitude_degrees: f64,
    pub longitude_degrees: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elevation_metres: Option<f64>,
    pub horizontal_uncertainty_metres: f64,
    pub location_source: LocationSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location_provider: Option<String>,
    pub acquired_utc: ProtocolTimestamp,
    pub persistence: SitePersistencePolicy,
    pub privacy: SitePrivacyPolicy,
    pub active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_decision_profile_id: Option<OpaqueId>,
    pub created_utc: ProtocolTimestamp,
    pub updated_utc: ProtocolTimestamp,
}

/// Why a site contract was refused.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum SiteContractError {
    #[error("monitored-site schema {observed} is not supported")]
    UnsupportedSchema { observed: String },
    #[error(
        "site label must be trimmed, non-empty, control-free UTF-8 within {maximum_characters} characters/{maximum_bytes} bytes"
    )]
    InvalidLabel {
        maximum_characters: usize,
        maximum_bytes: usize,
    },
    #[error("site latitude must be finite and lie in [-90, 90]")]
    InvalidLatitude,
    #[error("site longitude must be finite and lie in [-180, 180]")]
    InvalidLongitude,
    #[error("site elevation must be finite and lie in [{minimum}, {maximum}] metres")]
    InvalidElevation { minimum: f64, maximum: f64 },
    #[error("site horizontal uncertainty must be finite and lie in [0, {maximum}] metres")]
    InvalidHorizontalUncertainty { maximum: f64 },
    #[error("{location_source:?} location input is not admitted in this GIS-2 command boundary")]
    LocationSourceNotAdmitted { location_source: LocationSource },
    #[error("manual and map-click locations must not name an external provider")]
    UnexpectedLocationProvider,
    #[error("{location_source:?} locations must name a bounded provider")]
    MissingLocationProvider { location_source: LocationSource },
    #[error(
        "location provider must be trimmed, control-free UTF-8 within {maximum_characters} characters/{maximum_bytes} bytes"
    )]
    InvalidLocationProvider {
        maximum_characters: usize,
        maximum_bytes: usize,
    },
    #[error("site updated time precedes its creation time")]
    UpdatedBeforeCreated,
    #[error("site acquisition time is after its updated time")]
    AcquiredAfterUpdated,
}

impl MonitoredSiteDraft {
    /// Validates the complete language-neutral location record.
    ///
    /// # Errors
    ///
    /// Returns [`SiteContractError`] for invalid units, bounds, text, or source
    /// provenance.
    pub fn validate(&self) -> Result<(), SiteContractError> {
        validate_text(&self.label, MAX_SITE_LABEL_CHARACTERS, MAX_SITE_LABEL_BYTES).map_err(
            |()| SiteContractError::InvalidLabel {
                maximum_characters: MAX_SITE_LABEL_CHARACTERS,
                maximum_bytes: MAX_SITE_LABEL_BYTES,
            },
        )?;
        if !self.latitude_degrees.is_finite() || !(-90.0..=90.0).contains(&self.latitude_degrees) {
            return Err(SiteContractError::InvalidLatitude);
        }
        if !self.longitude_degrees.is_finite()
            || !(-180.0..=180.0).contains(&self.longitude_degrees)
        {
            return Err(SiteContractError::InvalidLongitude);
        }
        if self.elevation_metres.is_some_and(|elevation| {
            !elevation.is_finite()
                || !(MIN_ELEVATION_METRES..=MAX_ELEVATION_METRES).contains(&elevation)
        }) {
            return Err(SiteContractError::InvalidElevation {
                minimum: MIN_ELEVATION_METRES,
                maximum: MAX_ELEVATION_METRES,
            });
        }
        if !self.horizontal_uncertainty_metres.is_finite()
            || !(0.0..=MAX_HORIZONTAL_UNCERTAINTY_METRES)
                .contains(&self.horizontal_uncertainty_metres)
        {
            return Err(SiteContractError::InvalidHorizontalUncertainty {
                maximum: MAX_HORIZONTAL_UNCERTAINTY_METRES,
            });
        }
        match (self.location_source, self.location_provider.as_deref()) {
            (LocationSource::Manual | LocationSource::MapClick, None) => {}
            (LocationSource::Manual | LocationSource::MapClick, Some(_)) => {
                return Err(SiteContractError::UnexpectedLocationProvider);
            }
            (location_source, None) => {
                return Err(SiteContractError::MissingLocationProvider { location_source });
            }
            (_, Some(provider)) => {
                validate_text(
                    provider,
                    MAX_LOCATION_PROVIDER_CHARACTERS,
                    MAX_LOCATION_PROVIDER_BYTES,
                )
                .map_err(|()| SiteContractError::InvalidLocationProvider {
                    maximum_characters: MAX_LOCATION_PROVIDER_CHARACTERS,
                    maximum_bytes: MAX_LOCATION_PROVIDER_BYTES,
                })?;
            }
        }
        Ok(())
    }

    /// Applies the deliberately narrow GIS-2 input admission boundary.
    ///
    /// # Errors
    ///
    /// Returns [`SiteContractError::LocationSourceNotAdmitted`] for imported,
    /// OS, geocoder, and demo input. Their representable provenance is retained
    /// for future readers, but no current command may activate them.
    pub fn validate_current_command(&self) -> Result<(), SiteContractError> {
        self.validate()?;
        if !matches!(
            self.location_source,
            LocationSource::Manual | LocationSource::MapClick
        ) {
            return Err(SiteContractError::LocationSourceNotAdmitted {
                location_source: self.location_source,
            });
        }
        Ok(())
    }
}

impl MonitoredSite {
    /// Checks a current/persisted site independently of command admission.
    ///
    /// # Errors
    ///
    /// Returns [`SiteContractError`] when the schema, location, or timestamps
    /// are inconsistent.
    pub fn validate(&self) -> Result<(), SiteContractError> {
        if self.schema_version != MONITORED_SITE_STATE_SCHEMA {
            return Err(SiteContractError::UnsupportedSchema {
                observed: self.schema_version.clone(),
            });
        }
        self.as_draft().validate()?;
        if self.updated_utc < self.created_utc {
            return Err(SiteContractError::UpdatedBeforeCreated);
        }
        if self.acquired_utc > self.updated_utc {
            return Err(SiteContractError::AcquiredAfterUpdated);
        }
        Ok(())
    }

    /// A replacement-shaped view used by validators and registry updates.
    #[must_use]
    pub fn as_draft(&self) -> MonitoredSiteDraft {
        MonitoredSiteDraft {
            label: self.label.clone(),
            latitude_degrees: self.latitude_degrees,
            longitude_degrees: self.longitude_degrees,
            elevation_metres: self.elevation_metres,
            horizontal_uncertainty_metres: self.horizontal_uncertainty_metres,
            location_source: self.location_source,
            location_provider: self.location_provider.clone(),
            acquired_utc: self.acquired_utc,
            persistence: self.persistence,
            privacy: self.privacy,
            active: self.active,
            local_decision_profile_id: self.local_decision_profile_id.clone(),
        }
    }
}

fn validate_text(value: &str, maximum_characters: usize, maximum_bytes: usize) -> Result<(), ()> {
    if value.is_empty()
        || value.len() > maximum_bytes
        || value.chars().count() > maximum_characters
        || value.trim() != value
        || value.chars().any(char::is_control)
    {
        return Err(());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft() -> MonitoredSiteDraft {
        MonitoredSiteDraft {
            label: "Home".to_owned(),
            latitude_degrees: 35.25,
            longitude_degrees: -117.75,
            elevation_metres: Some(810.0),
            horizontal_uncertainty_metres: 25.0,
            location_source: LocationSource::MapClick,
            location_provider: None,
            acquired_utc: ProtocolTimestamp::parse("2026-08-24T12:00:00Z")
                .expect("valid timestamp"),
            persistence: SitePersistencePolicy::LocalFile,
            privacy: SitePrivacyPolicy::PrivateLocalExact,
            active: true,
            local_decision_profile_id: None,
        }
    }

    #[test]
    fn manual_and_map_click_inputs_are_bounded_and_admitted() {
        draft()
            .validate_current_command()
            .expect("map click admitted");
        let mut manual = draft();
        manual.location_source = LocationSource::Manual;
        manual.validate_current_command().expect("manual admitted");

        let mut invalid = draft();
        invalid.longitude_degrees = 181.0;
        assert_eq!(invalid.validate(), Err(SiteContractError::InvalidLongitude));

        let mut invalid = draft();
        invalid.label = " private ".to_owned();
        assert!(matches!(
            invalid.validate(),
            Err(SiteContractError::InvalidLabel { .. })
        ));
    }

    #[test]
    fn future_external_sources_are_representable_but_not_command_admitted() {
        for source in [
            LocationSource::Imported,
            LocationSource::OperatingSystem,
            LocationSource::Geocoder,
            LocationSource::Demo,
        ] {
            let mut future = draft();
            future.location_source = source;
            future.location_provider = Some("future.provider".to_owned());
            future.validate().expect("provenance is representable");
            assert_eq!(
                future.validate_current_command(),
                Err(SiteContractError::LocationSourceNotAdmitted {
                    location_source: source
                })
            );
        }
    }

    #[test]
    fn provider_provenance_cannot_be_ambiguous() {
        let mut manual = draft();
        manual.location_provider = Some("console".to_owned());
        assert_eq!(
            manual.validate(),
            Err(SiteContractError::UnexpectedLocationProvider)
        );

        let mut imported = draft();
        imported.location_source = LocationSource::Imported;
        assert_eq!(
            imported.validate(),
            Err(SiteContractError::MissingLocationProvider {
                location_source: LocationSource::Imported
            })
        );
    }
}
