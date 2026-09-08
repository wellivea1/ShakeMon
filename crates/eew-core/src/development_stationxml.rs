//! Exact, bounded metadata configuration for the development daemon.

use std::time::Duration;

use eew_domain::{DurationNanos, EndpointId, ProviderId, SourceIdentity};
use eew_ingest::{StationXmlLimitConfig, StationXmlLimits};
use serde::Deserialize;

use crate::{
    LiveStationXmlRegistryConfig, LiveStationXmlRetrievalLimits, LiveStationXmlRetrievalProfile,
    StationXmlStoreLimits, ValidatedSeedLinkProvider,
};

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DevelopmentStationXmlConfig {
    host: String,
    provider_id: String,
    rights_reference: String,
    refresh_interval_millis: u64,
    stale_after_millis: u64,
    maximum_attempts: usize,
    maximum_document_bytes: usize,
    request_timeout_millis: u64,
}

/// Validated one-station FDSN response request, bounded to at most four attempts.
/// Metadata retention follows its containing development run; no cache is resumed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ValidatedDevelopmentStationXml {
    registry: LiveStationXmlRegistryConfig,
    profile: LiveStationXmlRetrievalProfile,
    store_limits: StationXmlStoreLimits,
    maximum_attempts: usize,
    request_timeout: Duration,
    rights_reference: String,
}

impl ValidatedDevelopmentStationXml {
    #[must_use]
    pub const fn registry(&self) -> &LiveStationXmlRegistryConfig {
        &self.registry
    }
    #[must_use]
    pub const fn profile(&self) -> &LiveStationXmlRetrievalProfile {
        &self.profile
    }
    #[must_use]
    pub const fn store_limits(&self) -> StationXmlStoreLimits {
        self.store_limits
    }
    #[must_use]
    pub const fn maximum_attempts(&self) -> usize {
        self.maximum_attempts
    }
    #[must_use]
    pub const fn request_timeout(&self) -> Duration {
        self.request_timeout
    }
    #[must_use]
    pub fn rights_reference(&self) -> &str {
        &self.rights_reference
    }
}

impl DevelopmentStationXmlConfig {
    pub(crate) fn validate(
        self,
        provider: &ValidatedSeedLinkProvider,
    ) -> Result<ValidatedDevelopmentStationXml, Box<dyn std::error::Error>> {
        if !(10_000..=300_000).contains(&self.refresh_interval_millis)
            || !(self.refresh_interval_millis..=600_000).contains(&self.stale_after_millis)
            || !(1..=4).contains(&self.maximum_attempts)
            || !(1024..=1_048_576).contains(&self.maximum_document_bytes)
            || !(1_000..=20_000).contains(&self.request_timeout_millis)
        {
            return Err("requires refresh 10..300 seconds, stale cutoff refresh..600 seconds, 1..4 attempts, 1 KiB..1 MiB documents and 1..20 second requests".into());
        }
        if self.rights_reference.trim().is_empty()
            || self.rights_reference.trim() != self.rights_reference
            || self.rights_reference.len() > 512
            || self.rights_reference.chars().any(char::is_control)
        {
            return Err(
                "rights_reference requires 1..512 non-control bytes without edge whitespace".into(),
            );
        }
        let network = provider.station_key().network();
        let station = provider.station_key().station();
        let mut sources = Vec::new();
        let mut locations = Vec::new();
        let mut channels = Vec::new();
        for selector in provider.session().subscriptions()[0].selectors() {
            let compact = selector
                .strip_suffix(".D")
                .ok_or("metadata requires exact development selectors")?
                .replace('_', "");
            if compact.len() != 5
                || !compact
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
            {
                return Err("metadata requires exact location/channel selectors".into());
            }
            let location = compact[..2].to_owned();
            let channel = compact[2..].to_owned();
            let source = format!(
                "FDSN:{network}_{station}_{location}_{}_{}_{}",
                &channel[..1],
                &channel[1..2],
                &channel[2..]
            );
            sources.push(SourceIdentity::new(&source, &source)?);
            locations.push(location);
            channels.push(channel);
        }
        locations.sort();
        locations.dedup();
        channels.sort();
        channels.dedup();
        let target = format!(
            "/fdsnws/station/1/query?network={network}&station={station}&location={}&channel={}&level=response&includerestricted=false&format=xml&nodata=204",
            locations.join(","),
            channels.join(",")
        );
        let registry = LiveStationXmlRegistryConfig::new(
            ProviderId::new(self.provider_id)?,
            EndpointId::new(format!("https://{}", self.host))?,
            format!("https://{}{target}", self.host),
            sources,
            DurationNanos::from_nanos(self.refresh_interval_millis * 1_000_000),
            DurationNanos::from_nanos(self.stale_after_millis * 1_000_000),
            self.maximum_attempts,
            self.maximum_document_bytes,
        )?;
        let parser = StationXmlLimits::new(StationXmlLimitConfig {
            max_document_bytes: self.maximum_document_bytes,
            max_networks: 1,
            max_stations: 1,
            max_channels: 64,
            max_response_stages: 1024,
            max_response_values: 32768,
            max_elements: 65536,
            max_depth: 64,
        })?;
        let timeout_nanos = self.request_timeout_millis * 1_000_000;
        let profile = LiveStationXmlRetrievalProfile::new(
            &registry,
            self.host,
            target,
            "seismic-code-development/0.1",
            LiveStationXmlRetrievalLimits {
                maximum_header_bytes: 8192,
                maximum_header_fields: 64,
                connect_timeout_nanos: timeout_nanos.min(3_000_000_000),
                read_write_timeout_nanos: timeout_nanos.min(3_000_000_000),
                request_timeout_nanos: timeout_nanos,
                total_timeout_nanos: timeout_nanos,
            },
            parser,
        )?
        .with_repeated_utf8_charset()?
        .with_admission_profile(eew_ingest::StationXmlAdmissionProfile::ProviderV3)?;
        Ok(ValidatedDevelopmentStationXml {
            registry,
            profile,
            store_limits: StationXmlStoreLimits::new(
                parser,
                self.maximum_attempts,
                self.maximum_attempts,
            )?,
            maximum_attempts: self.maximum_attempts,
            request_timeout: Duration::from_millis(self.request_timeout_millis),
            rights_reference: self.rights_reference,
        })
    }
}
