use std::{collections::BTreeSet, time::Duration};

use serde::Serialize;

use crate::{FrameLimits, SeedLinkProtocol};

use super::SeedLinkTransportError;

const MAX_HOST_BYTES: usize = 253;
const MAX_CODE_BYTES: usize = 16;
const MAX_SELECTOR_BYTES: usize = 128;
const MAX_USER_AGENT_BYTES: usize = 128;
const MAX_SUBSCRIPTIONS: usize = 1_024;
const MAX_SELECTORS_PER_SUBSCRIPTION: usize = 64;
const MAX_NEGOTIATION_COMMANDS: usize = 66_560;
const MAX_CONNECTION_TIMEOUT: Duration = Duration::from_secs(300);
const MAX_NEGOTIATION_TIMEOUT: Duration = Duration::from_secs(300);

/// Explicit transport security. There is no automatic downgrade transition.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SeedLinkTransportSecurity {
    /// Authenticated TLS with platform trust and hostname verification.
    Tls,
    /// Explicit credential-free plaintext.
    Plaintext,
}

/// One exact SeedLink host, port, and immutable security profile.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct SeedLinkEndpoint {
    host: String,
    port: u16,
    security: SeedLinkTransportSecurity,
}

impl SeedLinkEndpoint {
    /// Validates a DNS/IPv4 host, non-zero port, and explicit security profile.
    pub fn new(
        host: impl Into<String>,
        port: u16,
        security: SeedLinkTransportSecurity,
    ) -> Result<Self, SeedLinkTransportError> {
        let host = host.into();
        validate_host(&host)?;
        if port == 0 {
            return Err(SeedLinkTransportError::invalid(
                "endpoint.port",
                "must be non-zero",
            ));
        }
        Ok(Self {
            host,
            port,
            security,
        })
    }

    /// Exact registered host used for DNS and TLS server-name verification.
    #[must_use]
    pub fn host(&self) -> &str {
        &self.host
    }

    /// Registered TCP port.
    #[must_use]
    pub const fn port(&self) -> u16 {
        self.port
    }

    /// Immutable configured security profile.
    #[must_use]
    pub const fn security(&self) -> SeedLinkTransportSecurity {
        self.security
    }
}

/// Stable network/station key for subscriptions and resume cursors.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct SeedLinkStationKey {
    network: String,
    station: String,
}

impl SeedLinkStationKey {
    /// Validates exact uppercase alphanumeric network and station codes.
    pub fn new(
        network: impl Into<String>,
        station: impl Into<String>,
    ) -> Result<Self, SeedLinkTransportError> {
        let network = network.into();
        let station = station.into();
        validate_code("subscription.network", &network)?;
        validate_code("subscription.station", &station)?;
        Ok(Self { network, station })
    }

    /// Exact network code.
    #[must_use]
    pub fn network(&self) -> &str {
        &self.network
    }

    /// Exact station code.
    #[must_use]
    pub fn station(&self) -> &str {
        &self.station
    }
}

/// One station context and its bounded channel selector set.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SeedLinkStationSubscription {
    key: SeedLinkStationKey,
    selectors: Vec<String>,
}

impl SeedLinkStationSubscription {
    /// Validates an explicit station and one or more injection-safe selectors.
    pub fn new(
        key: SeedLinkStationKey,
        selectors: Vec<String>,
    ) -> Result<Self, SeedLinkTransportError> {
        if selectors.is_empty() || selectors.len() > MAX_SELECTORS_PER_SUBSCRIPTION {
            return Err(SeedLinkTransportError::invalid(
                "subscription.selectors",
                format!("must contain between 1 and {MAX_SELECTORS_PER_SUBSCRIPTION} selectors"),
            ));
        }
        let mut seen = BTreeSet::new();
        for selector in &selectors {
            if selector.is_empty() || selector.len() > MAX_SELECTOR_BYTES {
                return Err(SeedLinkTransportError::invalid(
                    "subscription.selectors",
                    format!("each selector must contain 1 to {MAX_SELECTOR_BYTES} bytes"),
                ));
            }
            if !selector.bytes().all(|byte| byte.is_ascii_graphic()) {
                return Err(SeedLinkTransportError::invalid(
                    "subscription.selectors",
                    "selectors must be printable ASCII without whitespace",
                ));
            }
            if !seen.insert(selector.as_str()) {
                return Err(SeedLinkTransportError::invalid(
                    "subscription.selectors",
                    format!("duplicate selector '{selector}'"),
                ));
            }
        }
        Ok(Self { key, selectors })
    }

    /// Network/station identity.
    #[must_use]
    pub const fn key(&self) -> &SeedLinkStationKey {
        &self.key
    }

    /// Exact ordered selectors.
    #[must_use]
    pub fn selectors(&self) -> &[String] {
        &self.selectors
    }
}

/// Fully validated inputs for one exact-protocol SeedLink session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SeedLinkSessionConfig {
    endpoint: SeedLinkEndpoint,
    protocol: SeedLinkProtocol,
    subscriptions: Vec<SeedLinkStationSubscription>,
    user_agent: Option<String>,
    connection_timeout: Duration,
    negotiation_timeout: Duration,
    frame_limits: FrameLimits,
}

impl SeedLinkSessionConfig {
    /// Constructs a bounded session configuration.
    ///
    /// SeedLink 4 requires USERAGENT; the de facto v3 profile forbids it because
    /// that command is not part of the v3 command set.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        endpoint: SeedLinkEndpoint,
        protocol: SeedLinkProtocol,
        subscriptions: Vec<SeedLinkStationSubscription>,
        user_agent: Option<String>,
        connection_timeout: Duration,
        negotiation_timeout: Duration,
        frame_limits: FrameLimits,
    ) -> Result<Self, SeedLinkTransportError> {
        if subscriptions.is_empty() || subscriptions.len() > MAX_SUBSCRIPTIONS {
            return Err(SeedLinkTransportError::invalid(
                "subscriptions",
                format!("must contain between 1 and {MAX_SUBSCRIPTIONS} stations"),
            ));
        }
        let mut station_keys = BTreeSet::new();
        let mut command_count = 1_usize;
        for subscription in &subscriptions {
            if !station_keys.insert(subscription.key.clone()) {
                return Err(SeedLinkTransportError::invalid(
                    "subscriptions",
                    format!(
                        "duplicate station '{}_{}'",
                        subscription.key.network, subscription.key.station
                    ),
                ));
            }
            command_count = command_count
                .checked_add(subscription.selectors.len() + 2)
                .ok_or_else(|| {
                    SeedLinkTransportError::invalid(
                        "subscriptions",
                        "negotiation command count overflowed",
                    )
                })?;
        }
        if command_count > MAX_NEGOTIATION_COMMANDS {
            return Err(SeedLinkTransportError::invalid(
                "subscriptions",
                format!(
                    "would require {command_count} commands; maximum is {MAX_NEGOTIATION_COMMANDS}"
                ),
            ));
        }
        validate_timeout(
            "connection_timeout",
            connection_timeout,
            MAX_CONNECTION_TIMEOUT,
        )?;
        validate_timeout(
            "negotiation_timeout",
            negotiation_timeout,
            MAX_NEGOTIATION_TIMEOUT,
        )?;
        match (protocol, user_agent.as_deref()) {
            (SeedLinkProtocol::V4, Some(value)) => validate_user_agent(value)?,
            (SeedLinkProtocol::V4, None) => {
                return Err(SeedLinkTransportError::invalid(
                    "user_agent",
                    "is required for SeedLink 4",
                ));
            }
            (SeedLinkProtocol::V3, Some(_)) => {
                return Err(SeedLinkTransportError::invalid(
                    "user_agent",
                    "must be absent for the de facto SeedLink 3 profile",
                ));
            }
            (SeedLinkProtocol::V3, None) => {}
        }
        Ok(Self {
            endpoint,
            protocol,
            subscriptions,
            user_agent,
            connection_timeout,
            negotiation_timeout,
            frame_limits,
        })
    }

    /// Exact endpoint and immutable security profile.
    #[must_use]
    pub const fn endpoint(&self) -> &SeedLinkEndpoint {
        &self.endpoint
    }

    /// Exact configured wire protocol. Negotiation cannot fall back.
    #[must_use]
    pub const fn protocol(&self) -> SeedLinkProtocol {
        self.protocol
    }

    /// Ordered station subscriptions.
    #[must_use]
    pub fn subscriptions(&self) -> &[SeedLinkStationSubscription] {
        &self.subscriptions
    }

    /// Registered SeedLink 4 user agent, if applicable.
    #[must_use]
    pub fn user_agent(&self) -> Option<&str> {
        self.user_agent.as_deref()
    }

    /// One deadline spanning DNS, first-address TCP, and any TLS handshake.
    #[must_use]
    pub const fn connection_timeout(&self) -> Duration {
        self.connection_timeout
    }

    /// One deadline spanning every negotiation command and response.
    #[must_use]
    pub const fn negotiation_timeout(&self) -> Duration {
        self.negotiation_timeout
    }

    /// Bounds applied to every post-negotiation frame.
    #[must_use]
    pub const fn frame_limits(&self) -> FrameLimits {
        self.frame_limits
    }

    pub(super) fn resume_scope(&self) -> ResumeScope {
        ResumeScope {
            endpoint: self.endpoint.clone(),
            protocol: self.protocol,
            subscriptions: self.subscriptions.clone(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct ResumeScope {
    endpoint: SeedLinkEndpoint,
    protocol: SeedLinkProtocol,
    subscriptions: Vec<SeedLinkStationSubscription>,
}

fn validate_host(host: &str) -> Result<(), SeedLinkTransportError> {
    if host.is_empty() || host.len() > MAX_HOST_BYTES {
        return Err(SeedLinkTransportError::invalid(
            "endpoint.host",
            format!("must contain 1 to {MAX_HOST_BYTES} ASCII bytes"),
        ));
    }
    if host.ends_with('.') || host.contains(':') {
        return Err(SeedLinkTransportError::invalid(
            "endpoint.host",
            "must be a DNS or IPv4 name without a trailing dot or embedded port",
        ));
    }
    for label in host.split('.') {
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        {
            return Err(SeedLinkTransportError::invalid(
                "endpoint.host",
                "contains an invalid DNS/IPv4 label",
            ));
        }
    }
    Ok(())
}

fn validate_code(field: &'static str, value: &str) -> Result<(), SeedLinkTransportError> {
    if value.is_empty()
        || value.len() > MAX_CODE_BYTES
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
    {
        return Err(SeedLinkTransportError::invalid(
            field,
            format!("must contain 1 to {MAX_CODE_BYTES} uppercase ASCII letters or digits"),
        ));
    }
    Ok(())
}

fn validate_user_agent(value: &str) -> Result<(), SeedLinkTransportError> {
    if value.is_empty()
        || value.len() > MAX_USER_AGENT_BYTES
        || value.trim() != value
        || !value
            .bytes()
            .all(|byte| byte == b' ' || byte.is_ascii_graphic())
    {
        return Err(SeedLinkTransportError::invalid(
            "user_agent",
            format!(
                "must contain 1 to {MAX_USER_AGENT_BYTES} printable ASCII bytes without edge whitespace"
            ),
        ));
    }
    Ok(())
}

fn validate_timeout(
    field: &'static str,
    value: Duration,
    maximum: Duration,
) -> Result<(), SeedLinkTransportError> {
    if value.is_zero() || value > maximum {
        return Err(SeedLinkTransportError::invalid(
            field,
            format!("must be greater than zero and at most {maximum:?}"),
        ));
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::time::Duration;

    use crate::{FrameLimits, SeedLinkProtocol};

    use super::{
        SeedLinkEndpoint, SeedLinkSessionConfig, SeedLinkStationKey, SeedLinkStationSubscription,
        SeedLinkTransportSecurity,
    };

    fn subscription() -> SeedLinkStationSubscription {
        SeedLinkStationSubscription::new(
            SeedLinkStationKey::new("FR", "RUSF").expect("valid key"),
            vec!["00_HH?.D".to_owned()],
        )
        .expect("valid subscription")
    }

    fn endpoint(security: SeedLinkTransportSecurity) -> SeedLinkEndpoint {
        SeedLinkEndpoint::new("rtserve.test", 18_000, security).expect("valid endpoint")
    }

    #[test]
    fn endpoint_retains_explicit_security() {
        let endpoint = endpoint(SeedLinkTransportSecurity::Plaintext);
        assert_eq!(endpoint.host(), "rtserve.test");
        assert_eq!(endpoint.port(), 18_000);
        assert_eq!(endpoint.security(), SeedLinkTransportSecurity::Plaintext);
    }

    #[test]
    fn endpoint_rejects_injection_and_ambiguous_ports() {
        assert!(
            SeedLinkEndpoint::new(
                "rtserve.test\r\nDATA",
                18_000,
                SeedLinkTransportSecurity::Tls
            )
            .is_err()
        );
        assert!(
            SeedLinkEndpoint::new("rtserve.test:18000", 18_000, SeedLinkTransportSecurity::Tls)
                .is_err()
        );
        assert!(SeedLinkEndpoint::new("rtserve.test", 0, SeedLinkTransportSecurity::Tls).is_err());
    }

    #[test]
    fn station_identity_is_exact_and_bounded() {
        let key = SeedLinkStationKey::new("FR", "RUSF").expect("valid key");
        assert_eq!(key.network(), "FR");
        assert_eq!(key.station(), "RUSF");
        assert!(SeedLinkStationKey::new("fr", "RUSF").is_err());
        assert!(SeedLinkStationKey::new("FR", "RU SF").is_err());
    }

    #[test]
    fn selector_rejects_duplicates_and_command_injection() {
        let key = SeedLinkStationKey::new("FR", "RUSF").expect("valid key");
        assert!(
            SeedLinkStationSubscription::new(
                key.clone(),
                vec!["00_HH?.D".to_owned(), "00_HH?.D".to_owned()]
            )
            .is_err()
        );
        assert!(
            SeedLinkStationSubscription::new(key, vec!["00_HHZ.D\r\nDATA".to_owned()]).is_err()
        );
    }

    #[test]
    fn v3_forbids_user_agent_and_v4_requires_it() {
        let frame_limits = FrameLimits::conservative();
        assert!(
            SeedLinkSessionConfig::new(
                endpoint(SeedLinkTransportSecurity::Plaintext),
                SeedLinkProtocol::V3,
                vec![subscription()],
                Some("eew-test/1".to_owned()),
                Duration::from_secs(2),
                Duration::from_secs(2),
                frame_limits,
            )
            .is_err()
        );
        assert!(
            SeedLinkSessionConfig::new(
                endpoint(SeedLinkTransportSecurity::Tls),
                SeedLinkProtocol::V4,
                vec![subscription()],
                None,
                Duration::from_secs(2),
                Duration::from_secs(2),
                frame_limits,
            )
            .is_err()
        );
    }

    #[test]
    fn duplicate_station_context_is_rejected() {
        let frame_limits = FrameLimits::conservative();
        assert!(
            SeedLinkSessionConfig::new(
                endpoint(SeedLinkTransportSecurity::Plaintext),
                SeedLinkProtocol::V3,
                vec![subscription(), subscription()],
                None,
                Duration::from_secs(2),
                Duration::from_secs(2),
                frame_limits,
            )
            .is_err()
        );
    }
}
