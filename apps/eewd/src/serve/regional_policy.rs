//! Local signed read-only transport for acknowledged regional decision cuts.

mod custody;

use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use eew_backend::{
    DEFAULT_MAX_FRAME_BYTES,
    decision::{
        DECISION_VIEW_SCHEMA, REGIONAL_DECISION_EPOCH_PREFIX, REGIONAL_DECISION_HEARTBEAT_INTERVAL,
    },
    read_frame,
};
use eew_core::{Clock, SystemClock};
use eew_domain::ContentHash;
use eew_protocol::{
    BackendMode, BackendPublication, Capabilities, Change, ClockRunState, ClockState, DELTA_SCHEMA,
    Delta, HelloDirection, Lifecycle, Limits, LogicalMessage, OpaqueId, Operation,
    PROTOCOL_VERSION, ProducerIdentity, ProtocolTimestamp, Rate, SERVER_HELLO_SCHEMA,
    SNAPSHOT_SCHEMA, Sequence, ServerHello, Sha256Hex, Snapshot,
    signed::{DevelopmentSigner, SignedSessionRequest},
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::{Semaphore, broadcast, watch},
    task::JoinSet,
    time::timeout,
};

use self::custody::{Chain, Publication, retired_cut};
use super::recorded_policy_relay::{send, wait_for_observer_close};

const READ_INTERVAL: Duration = Duration::from_millis(50);
const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
const HISTORY: u16 = 16;
const CLIENTS: usize = 4;
const QUALIFICATION: &str = "experimental local observation of acknowledged regional decisions; original producer clocks are retained; current leases and host UTC are unqualified; warning and protective-action capability disabled";

struct Stream {
    latest: Mutex<Option<Arc<Publication>>>,
    updates: broadcast::Sender<Arc<Publication>>,
    recovered: watch::Receiver<bool>,
    instance: OpaqueId,
    epoch: OpaqueId,
    producer: ProducerIdentity,
    clock: SystemClock,
}

impl Stream {
    fn publish(&self, cut: Publication) -> Result<()> {
        let cut = Arc::new(cut);
        let mut latest = self
            .latest
            .lock()
            .map_err(|_| anyhow::anyhow!("regional decision state unavailable"))?;
        *latest = Some(cut.clone());
        // A cut remains recoverable when there are no subscribers.
        drop(self.updates.send(cut));
        Ok(())
    }

    async fn tail(&self, mut chain: Chain, declaration: ContentHash) -> Result<()> {
        loop {
            chain.require_unretired(declaration)?;
            if let Some(cut) = chain.next(&self.producer).await? {
                self.publish(cut)?;
            } else {
                tokio::time::sleep(READ_INTERVAL).await;
            }
        }
    }

    async fn session<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        mut wire: S,
        signer: &DevelopmentSigner,
    ) -> Result<()> {
        let request: SignedSessionRequest = timeout(
            HELLO_TIMEOUT,
            read_frame(&mut wire, DEFAULT_MAX_FRAME_BYTES),
        )
        .await??;
        request.validate()?;
        ensure!(
            request.recorded_policy_start.is_none(),
            "recorded start requires a recorded policy relay"
        );
        ensure!(
            request
                .hello
                .supported_protocol_versions
                .iter()
                .any(|v| v == PROTOCOL_VERSION)
                && request
                    .hello
                    .supported_product_schema_versions
                    .iter()
                    .any(|v| v == DECISION_VIEW_SCHEMA),
            "receiver does not support signed regional decision state"
        );
        let maximum = u32::try_from(
            request
                .hello
                .maximum_message_bytes
                .min(u64::from(DEFAULT_MAX_FRAME_BYTES)),
        )?;
        let caps = Capabilities {
            protocol_versions: vec![PROTOCOL_VERSION.to_owned()],
            product_schema_versions: vec![DECISION_VIEW_SCHEMA.to_owned()],
            commands: Vec::new(),
            modes: vec![BackendMode::LiveShadow],
            limits: Limits {
                maximum_message_bytes: u64::from(maximum),
                maximum_snapshot_products: 1,
                maximum_delta_changes: 1,
                maximum_waveform_viewport_samples: 1,
                journal_capacity: u32::from(HISTORY),
                maximum_monitored_sites: 1,
            },
        };
        let mut recovered = self.recovered.clone();
        tokio::select! {
            ready = recovered.wait_for(|ready| *ready) => {
                ready.context("regional decision prefix recovery stopped")?;
            }
            ended = wait_for_observer_close(&mut wire) => return ended,
        }
        let mut sender = signer.session(request.session_nonce);
        let now = ProtocolTimestamp::from_utc(self.clock.now()?.utc.utc());
        let hello = ServerHello {
            schema_version: SERVER_HELLO_SCHEMA.to_owned(),
            protocol_version: PROTOCOL_VERSION.to_owned(),
            direction: HelloDirection::ServerToClient,
            message_id: OpaqueId::new("message_id", "regional-policy.hello")?,
            generated_utc: now,
            service_instance_id: self.instance.clone(),
            stream_epoch: self.epoch.clone(),
            mode: BackendMode::LiveShadow,
            build: self.producer.build.clone(),
            selected_protocol_version: PROTOCOL_VERSION.to_owned(),
            capabilities: caps.clone(),
            resnapshot_required: true,
        };
        hello.validate()?;
        send(
            &mut wire,
            &mut sender,
            LogicalMessage::ServerHello(Box::new(hello)),
            now,
            maximum,
        )
        .await?;

        let (latest, mut updates) = {
            let latest = self
                .latest
                .lock()
                .map_err(|_| anyhow::anyhow!("regional decision state unavailable"))?;
            (latest.clone(), self.updates.subscribe())
        };
        let mut sequence = latest.as_ref().map_or(Sequence::ORIGIN, |cut| cut.sequence);
        let at = self.clock.now()?;
        let now = ProtocolTimestamp::from_utc(at.utc.utc());
        let snapshot = Snapshot {
            schema_version: SNAPSHOT_SCHEMA.to_owned(),
            protocol_version: PROTOCOL_VERSION.to_owned(),
            message_id: OpaqueId::new(
                "message_id",
                format!("regional-policy.snapshot.{sequence}"),
            )?,
            generated_utc: now,
            backend_publication: Some(BackendPublication::host_unqualified(now, at.monotonic)),
            service_instance_id: self.instance.clone(),
            stream_epoch: self.epoch.clone(),
            mode: BackendMode::LiveShadow,
            sequence,
            earliest_journal_sequence_available: sequence,
            clock: clock_state(now),
            capabilities: caps.clone(),
            products: latest.into_iter().map(|cut| cut.envelope.clone()).collect(),
            qualification: Some(QUALIFICATION.to_owned()),
        };
        snapshot.validate(caps.limits)?;
        send(
            &mut wire,
            &mut sender,
            LogicalMessage::Snapshot(Box::new(snapshot)),
            now,
            maximum,
        )
        .await?;

        let mut ordinal = 0_u64;
        loop {
            let previous_sequence = sequence;
            let update = tokio::select! {
                // This stream is read-only after the hello. Watch the peer
                // even while there is nothing to write so its slot is reusable.
                ended = wait_for_observer_close(&mut wire) => return ended,
                update = timeout(REGIONAL_DECISION_HEARTBEAT_INTERVAL, updates.recv()) => update,
            };
            let changes = match update {
                Ok(Ok(cut)) => {
                    ensure!(
                        sequence.next() == Some(cut.sequence),
                        "regional decision receiver must resnapshot"
                    );
                    sequence = cut.sequence;
                    vec![Change {
                        operation: if cut.envelope.lifecycle == Lifecycle::Final {
                            Operation::Finalize
                        } else {
                            Operation::Upsert
                        },
                        product: cut.envelope.clone(),
                    }]
                }
                Ok(Err(error)) => return Err(error.into()),
                Err(_) => Vec::new(),
            };
            let at = self.clock.now()?;
            let now = ProtocolTimestamp::from_utc(at.utc.utc());
            ordinal += 1;
            let delta = Delta {
                schema_version: DELTA_SCHEMA.to_owned(),
                protocol_version: PROTOCOL_VERSION.to_owned(),
                message_id: OpaqueId::new(
                    "message_id",
                    format!("regional-policy.delta.{sequence}.{ordinal}"),
                )?,
                generated_utc: now,
                backend_publication: Some(BackendPublication::host_unqualified(now, at.monotonic)),
                service_instance_id: self.instance.clone(),
                stream_epoch: self.epoch.clone(),
                previous_sequence,
                sequence,
                clock: clock_state(now),
                coalesced: false,
                coalesced_from_sequence: None,
                changes,
            };
            delta.validate(caps.limits)?;
            send(
                &mut wire,
                &mut sender,
                LogicalMessage::Delta(Box::new(delta)),
                now,
                maximum,
            )
            .await?;
        }
    }
}

fn clock_state(now: ProtocolTimestamp) -> ClockState {
    ClockState {
        state: ClockRunState::Paused,
        observed_at_utc: now,
        data_time_utc: None,
        replay_position_ns: None,
        clock_uncertainty_ns: 0,
        rate: Rate::ORIGINAL,
    }
}

pub(crate) async fn policy_predecessor(
    input: &[String],
    producer: &ProducerIdentity,
) -> Result<Option<eewd::regional_policy_publication::recovery::Predecessor>> {
    use eewd::regional_policy_publication::recovery::Pin;
    match input {
        [] => Ok(None),
        [root, declaration, cut, sha256] => {
            let declaration_sha256 = ContentHash::from_hex(declaration)?;
            let pin = Pin {
                declaration_sha256,
                cut: cut.parse()?,
                cut_sha256: ContentHash::from_hex(sha256)?,
            };
            let mut chain = Chain::open(Path::new(root), declaration_sha256).await?;
            chain.require_unretired(declaration_sha256)?;
            let (predecessor, _) = chain.predecessor(pin, producer).await?;
            Ok(Some(predecessor))
        }
        _ => {
            anyhow::bail!("expected regional policy directory, declaration hash, cut and cut hash")
        }
    }
}

pub(crate) async fn run(
    input: &[String],
    retirement: &[String],
    endpoint: &str,
    key: &Path,
    instance_id: Option<&str>,
) -> Result<()> {
    let [path, declaration] = input else {
        anyhow::bail!("expected a regional policy directory and declaration SHA-256");
    };
    let expected = ContentHash::from_hex(declaration)?;
    let mut chain = Chain::open(Path::new(path), expected).await?;
    let signer = super::load_development_signer(key)?;
    let mut producer = super::development_producer()?;
    producer.component = "eewd/regional-policy-relay".to_owned();
    producer.configuration_sha256 = Sha256Hex::from_content_hash(expected);
    let (mark_recovered, recovered) = watch::channel(false);
    let stream = Arc::new(Stream {
        latest: Mutex::new(None),
        updates: broadcast::channel(usize::from(HISTORY)).0,
        recovered,
        instance: OpaqueId::new(
            "service_instance_id",
            instance_id.map_or_else(|| super::runtime_identity("regional-policy"), str::to_owned),
        )?,
        epoch: OpaqueId::new(
            "stream_epoch",
            format!("{REGIONAL_DECISION_EPOCH_PREFIX}{}", expected.to_hex()),
        )?,
        producer,
        clock: SystemClock::new(),
    });
    let mut bound = super::Endpoint::bind(endpoint)?;
    let tail = async {
        match retirement {
            [] => chain.require_unretired(expected)?,
            [root, recovery_hash] => {
                let retired = retired_cut(
                    &mut chain,
                    Path::new(root),
                    expected,
                    ContentHash::from_hex(recovery_hash)?,
                    &stream.producer,
                )
                .await?;
                stream.publish(retired)?;
                mark_recovered.send_replace(true);
                return std::future::pending::<Result<()>>().await;
            }
            _ => anyhow::bail!("expected successor policy directory and recovery hash"),
        }
        while let Some(publication) = chain.next(&stream.producer).await? {
            stream.publish(publication)?;
        }
        chain.require_unretired(expected)?;
        mark_recovered.send_replace(true);
        stream.tail(chain, expected).await
    };
    tokio::pin!(tail);
    let client_slots = Arc::new(Semaphore::new(CLIENTS));
    let mut clients = JoinSet::new();
    loop {
        tokio::select! {
            stop = tokio::signal::ctrl_c() => {
                stop?;
                return Ok(());
            }
            outcome = &mut tail => return outcome.context("verify regional decision publication"),
            Some(result) = clients.join_next(), if !clients.is_empty() => {
                if let Err(error) = result {
                    tracing::warn!(%error, "regional policy receiver task ended");
                }
            }
            connected = bound.accept() => {
                let wire = connected?;
                let Ok(permit) = client_slots.clone().try_acquire_owned() else {
                    tracing::warn!("regional policy receiver capacity");
                    continue;
                };
                let stream = stream.clone();
                let signer = signer.clone();
                clients.spawn(async move {
                    let _permit = permit;
                    if let Err(error) = stream.session(wire, &signer).await {
                        tracing::warn!(%error, "regional policy transport ended");
                    }
                });
            }
        }
    }
}
