//! Subscription and durable-input admission shared by recorded regional ingress.
//!
//! Cursors belong to one provider/endpoint/session configuration and one station.
//! They describe verified durable input, not scientific success or sample loss.

use eew_capture::VerifiedCapture;
use eew_domain::{ContentHash, EndpointId, ProviderId};
use eew_ingest::{
    AdmittedStationXmlSnapshot, ResumeState, SeedLinkProtocol, SeedLinkSessionConfig,
    SeedLinkStationKey, SequenceDisposition, SequenceTracker, WaveformSourceIdentity,
};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::{
    NormalizedWaveformRecord,
    normalization::{admit_seedlink_input, normalize_admitted_seedlink_capture},
};

pub struct SeedLinkIngressConnection {
    provider: ProviderId,
    endpoint: EndpointId,
    session: SeedLinkSessionConfig,
    resume: ResumeState,
    sequences: SequenceTracker,
    latest_payload: std::collections::BTreeMap<SeedLinkStationKey, ContentHash>,
}

pub struct SeedLinkIngressAdmission {
    pub station: SeedLinkStationKey,
    pub sequence: SequenceDisposition,
    pub record: NormalizedWaveformRecord,
}

impl SeedLinkIngressConnection {
    /// This consumer accepts exact channel/location data selectors only. Broader
    /// transport selectors retain their existing readers and finite-run behavior.
    pub fn new(
        provider: ProviderId,
        endpoint: EndpointId,
        session: SeedLinkSessionConfig,
    ) -> Result<Self, SeedLinkIngressError> {
        let security = match session.endpoint().security() {
            eew_ingest::SeedLinkTransportSecurity::Tls => "tls",
            eew_ingest::SeedLinkTransportSecurity::Plaintext => "plaintext",
        };
        if endpoint.as_str()
            != format!(
                "seedlink{}+{security}://{}:{}",
                session.protocol().as_str(),
                session.endpoint().host(),
                session.endpoint().port()
            )
        {
            return Err(SeedLinkIngressError::ConnectionIdentity);
        }
        for subscription in session.subscriptions() {
            for selector in subscription.selectors() {
                let (code, format) = selector
                    .rsplit_once('.')
                    .ok_or(SeedLinkIngressError::Selector)?;
                let alphanumeric = |code: &str| {
                    code.bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
                };
                let exact = match session.protocol() {
                    SeedLinkProtocol::V3 => format == "D" && code.len() == 5 && alphanumeric(code),
                    SeedLinkProtocol::V4 => {
                        let fields: Vec<_> = code.split('_').collect();
                        matches!(format, "2D" | "3D")
                            && fields.len() == 4
                            && (fields[0].is_empty() || fields[0].len() == 2)
                            && fields[1..].iter().all(|f| f.len() == 1)
                            && fields.iter().all(|f| alphanumeric(f))
                    }
                };
                if !exact {
                    return Err(SeedLinkIngressError::Selector);
                }
            }
        }
        let sequences = SequenceTracker::new(session.protocol(), session.subscriptions().len())?;
        let resume = ResumeState::new(&session);
        Ok(Self {
            provider,
            endpoint,
            session,
            resume,
            sequences,
            latest_payload: Default::default(),
        })
    }

    pub fn session(&self) -> &SeedLinkSessionConfig {
        &self.session
    }
    pub fn resume(&self) -> &ResumeState {
        &self.resume
    }

    /// Consumes a genuinely verified capture. A failed binding, subscription or
    /// normalization does not advance any station's cursor or sequence state.
    /// An epoch refusal follows exact subscription and sequence conflict checks.
    pub fn admit_verified(
        &mut self,
        capture: &VerifiedCapture,
        snapshots: &[&AdmittedStationXmlSnapshot],
    ) -> Result<SeedLinkIngressAdmission, SeedLinkIngressError> {
        let format = self.bound_frame_format(capture.record())?;
        let admitted = admit_seedlink_input(capture.record(), self.session.protocol())?;
        let station = self.subscribed_station(admitted.source(), format)?;
        let station_id = format!("{}_{}", station.network(), station.station());
        let sequence_number = capture.record().metadata().identity().sequence().get();
        let payload = ContentHash::from_bytes(Sha256::digest(capture.record().payload()).into());
        let sequence = self.sequences.classify(&station_id, sequence_number)?;
        if matches!(sequence, SequenceDisposition::Duplicate { .. })
            && self.latest_payload.get(&station) != Some(&payload)
        {
            return Err(SeedLinkIngressError::SequenceConflict);
        }
        let record = normalize_admitted_seedlink_capture(capture, admitted, snapshots)?;
        if !matches!(
            sequence,
            SequenceDisposition::Duplicate { .. } | SequenceDisposition::Reordered { .. }
        ) {
            self.resume
                .set_cursor(&self.session, &station, sequence_number)?;
            self.latest_payload.insert(station.clone(), payload);
        }
        self.sequences.observe(&station_id, sequence_number)?;
        Ok(SeedLinkIngressAdmission {
            station,
            sequence,
            record,
        })
    }
    /// Reuses the configured provider, exact wire format, decoded channel and
    /// pinned epoch checks. The provisional lane cannot mutate a durable cursor.
    pub fn ingest_shadow(
        &self,
        pipeline: &mut crate::ShadowDetectorInputPipeline,
        input: &crate::PreparedRawInput,
        snapshots: &[&AdmittedStationXmlSnapshot],
        clock: &dyn crate::Clock,
    ) -> Result<
        (
            crate::ComponentInputObservation,
            Vec<crate::ShadowDetectorInputFrame>,
        ),
        SeedLinkIngressError,
    > {
        let format = self.bound_frame_format(input.record())?;
        let record = crate::normalization::normalize_uncommitted_seedlink_input(
            input,
            self.session.protocol(),
            snapshots,
        )?;
        self.subscribed_station(record.admitted_miniseed().source(), format)?;
        Ok(pipeline.ingest_normalized(record, clock)?)
    }

    fn bound_frame_format(
        &self,
        raw: &eew_domain::RawTransportRecord,
    ) -> Result<eew_ingest::SeedLinkPayloadFormat, SeedLinkIngressError> {
        let identity = raw.metadata().identity();
        if identity.provider() != &self.provider || identity.endpoint() != &self.endpoint {
            return Err(SeedLinkIngressError::ConnectionIdentity);
        }
        let frame = eew_ingest::parse_exact_frame(
            self.session.protocol(),
            raw.payload(),
            self.session.frame_limits(),
        )
        .map_err(crate::NormalizationError::from)?;
        Ok(frame.format())
    }

    fn subscribed_station(
        &self,
        source: &WaveformSourceIdentity,
        format: eew_ingest::SeedLinkPayloadFormat,
    ) -> Result<SeedLinkStationKey, SeedLinkIngressError> {
        let station = SeedLinkStationKey::new(source.network(), source.station())?;
        let subscription = self
            .session
            .subscriptions()
            .iter()
            .find(|s| s.key() == &station)
            .ok_or(SeedLinkIngressError::Station)?;
        let selector = match self.session.protocol() {
            SeedLinkProtocol::V3 => format!("{}{}.D", source.location(), source.channel()),
            SeedLinkProtocol::V4 => {
                let format = match format {
                    eew_ingest::SeedLinkPayloadFormat::MiniSeed2 => "2D",
                    eew_ingest::SeedLinkPayloadFormat::MiniSeed3 => "3D",
                    _ => return Err(SeedLinkIngressError::Selector),
                };
                let prefix = format!("FDSN:{}_{}_", source.network(), source.station());
                let stream = source
                    .source()
                    .canonical()
                    .strip_prefix(&prefix)
                    .ok_or(SeedLinkIngressError::Selector)?;
                format!("{stream}.{format}")
            }
        };
        if !subscription.selectors().contains(&selector) {
            return Err(SeedLinkIngressError::Selector);
        }
        Ok(station)
    }
}

#[derive(Debug, Error)]
pub enum SeedLinkIngressError {
    #[error(transparent)]
    Dsp(#[from] crate::DetectorInputPipelineError),
    #[error("capture provider/endpoint differs from the configured connection")]
    ConnectionIdentity,
    #[error("decoded station is outside the configured subscriptions")]
    Station,
    #[error("recorded ingress requires a subscribed exact channel/location data selector")]
    Selector,
    #[error("the latest station sequence was reused with conflicting payload bytes")]
    SequenceConflict,
    #[error(transparent)]
    Normalization(#[from] crate::NormalizationError),
    #[error(transparent)]
    Transport(#[from] eew_ingest::SeedLinkTransportError),
    #[error(transparent)]
    Sequence(#[from] eew_ingest::SequenceError),
}
