//! Subscription and durable-input admission shared by recorded regional ingress.
//!
//! Admission and resume follow each station's normalized input. Raw payload
//! identity is also retained at the verified transport frontier, independently
//! of metadata eligibility.

use std::collections::{BTreeMap, VecDeque};

use eew_capture::VerifiedCapture;
use eew_domain::{ContentHash, EndpointId, ProviderId, RecordIdentity, TransportSessionId};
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
    latest_payload: BTreeMap<SeedLinkStationKey, ContentHash>,
    verified_payloads: BTreeMap<SeedLinkStationKey, VecDeque<VerifiedPayload>>,
}

// A live route or replay can interleave the first successor receipts with
// the predecessor. Older sessions retain their immutable capture evidence.
const VERIFIED_SESSION_HEADS: usize = 2;

struct VerifiedPayload {
    session: TransportSessionId,
    sequence: u64,
    digest: ContentHash,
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
            latest_payload: BTreeMap::new(),
            verified_payloads: BTreeMap::new(),
        })
    }

    pub fn session(&self) -> &SeedLinkSessionConfig {
        &self.session
    }
    pub fn resume(&self) -> &ResumeState {
        &self.resume
    }

    /// Consumes a genuinely verified capture. Binding and subscription checks
    /// precede transport custody. Normalization must succeed to advance the
    /// resume cursor or the corresponding admission sequence.
    pub fn admit_verified(
        &mut self,
        capture: &VerifiedCapture,
        snapshots: &[&AdmittedStationXmlSnapshot],
    ) -> Result<SeedLinkIngressAdmission, SeedLinkIngressError> {
        self.admit_verified_ordered(capture, snapshots, None)
    }

    /// Admits the first covered successor of a V4 reset or preserves a
    /// proved overlap without changing the cursor. The recorded caller must
    /// pin and verify the original journal order before using this entry point.
    pub fn admit_verified_after_recorded_reset(
        &mut self,
        capture: &VerifiedCapture,
        snapshots: &[&AdmittedStationXmlSnapshot],
        station: &SeedLinkStationKey,
        original_sequence: SequenceDisposition,
    ) -> Result<SeedLinkIngressAdmission, SeedLinkIngressError> {
        self.admit_verified_ordered(capture, snapshots, Some((station, original_sequence)))
    }

    fn admit_verified_ordered(
        &mut self,
        capture: &VerifiedCapture,
        snapshots: &[&AdmittedStationXmlSnapshot],
        recorded_reset: Option<(&SeedLinkStationKey, SequenceDisposition)>,
    ) -> Result<SeedLinkIngressAdmission, SeedLinkIngressError> {
        let format = self.bound_frame_format(capture.record())?;
        let admitted = admit_seedlink_input(capture.record(), self.session.protocol())?;
        let station = self.subscribed_station(admitted.source(), format)?;
        let station_id = format!("{}_{}", station.network(), station.station());
        let identity = capture.record().metadata().identity();
        let sequence_number = identity.sequence().get();
        let payload = ContentHash::from_bytes(Sha256::digest(capture.record().payload()).into());
        let normalized_order = self.sequences.classify(&station_id, sequence_number)?;
        let sequence = if let Some((expected, original)) = recorded_reset {
            if &station != expected
                || self.session.protocol() != SeedLinkProtocol::V4
                || !matches!(
                    original,
                    SequenceDisposition::Contiguous { current, .. }
                        | SequenceDisposition::Discontinuity { current, .. }
                        | SequenceDisposition::Duplicate { sequence: current }
                        | SequenceDisposition::Reordered { current, .. } if current == sequence_number
                )
            {
                return Err(SeedLinkIngressError::RecordedResetOrder);
            }
            original
        } else {
            normalized_order
        };
        if recorded_reset.is_none()
            && matches!(sequence, SequenceDisposition::Duplicate { .. })
            && self.latest_payload.get(&station) != Some(&payload)
        {
            return Err(SeedLinkIngressError::SequenceConflict);
        }
        self.bind_verified_payload(&station, identity, payload)?;
        let record = normalize_admitted_seedlink_capture(capture, admitted, snapshots)?;
        if !matches!(
            sequence,
            SequenceDisposition::Duplicate { .. } | SequenceDisposition::Reordered { .. }
        ) {
            self.resume
                .set_cursor(&self.session, &station, sequence_number)?;
            self.latest_payload.insert(station.clone(), payload);
            // No normalized sequence state changes while metadata is refused.
            if recorded_reset.is_some() {
                self.sequences.observe(&station_id, 0)?;
            }
            self.sequences.observe(&station_id, sequence_number)?;
        }
        Ok(SeedLinkIngressAdmission {
            station,
            sequence,
            record,
        })
    }
    fn bind_verified_payload(
        &mut self,
        station: &SeedLinkStationKey,
        identity: &RecordIdentity,
        digest: ContentHash,
    ) -> Result<(), SeedLinkIngressError> {
        let heads = self.verified_payloads.entry(station.clone()).or_default();
        let sequence = identity.sequence().get();
        if let Some(head) = heads
            .iter_mut()
            .find(|head| &head.session == identity.session())
        {
            match SequenceDisposition::following(self.session.protocol(), head.sequence, sequence) {
                SequenceDisposition::Duplicate { .. } => {
                    if head.digest != digest {
                        return Err(SeedLinkIngressError::SequenceConflict);
                    }
                }
                SequenceDisposition::Reordered { .. } => {}
                _ => {
                    head.sequence = sequence;
                    head.digest = digest;
                }
            }
        } else {
            if heads.len() == VERIFIED_SESSION_HEADS {
                heads.pop_front();
            }
            heads.push_back(VerifiedPayload {
                session: identity.session().clone(),
                sequence,
                digest,
            });
        }
        Ok(())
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
    #[error("recorded reset continuation does not match the verified V4 station and receipt")]
    RecordedResetOrder,
    #[error(transparent)]
    Normalization(#[from] crate::NormalizationError),
    #[error(transparent)]
    Transport(#[from] eew_ingest::SeedLinkTransportError),
    #[error(transparent)]
    Sequence(#[from] eew_ingest::SequenceError),
}
