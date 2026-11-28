//! Headless, authenticated observer of experimental decision state and policy replay.

use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use clap::Args;
use eew_backend::{
    client_hello,
    decision::{
        DECISION_VIEW_SCHEMA, DecisionView, is_regional_clock_recovery,
        regional_decision_declaration, regional_successor_declaration,
    },
    frame::{DEFAULT_MAX_FRAME_BYTES, read_frame, write_frame},
    site::policy::{EVALUATIONS_SCHEMA, EvaluationHistory, PREVIEW_SCHEMA, PolicyPreview},
};
use eew_core::{Clock, SystemClock};
use eew_protocol::{
    BackendMode, BuildIdentity, ClientReducer, Lifecycle, Limits, LogicalMessage, OpaqueId,
    PROTOCOL_VERSION, ProductKind, ProtocolTimestamp, Sha256Hex,
    signed::{
        ReceiveClock, RecordedPolicyStart, SignedMessage, SignedReceiver, SignedSessionRequest,
        TrustedBackendKey, VerifiedMessage, signed_frame_limit,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    time::{Instant, timeout_at},
};

mod recovery;

const MAX_TRANSCRIPT_BYTES: u64 = 268_435_456;
const FOOTER_BYTES: usize = 4096;
const MAX_SESSIONS: u32 = 32;
const MAX_CONSECUTIVE_RETRIES: u32 = 16;
const LINKED_SUCCESSOR: &str = "linked_regional_successor";

#[derive(Debug, Args)]
pub(crate) struct Options {
    /// Platform-local daemon endpoint. Defaults to the current user's endpoint.
    #[arg(long)]
    endpoint: Option<String>,
    /// Original 32-byte Ed25519 public key in lowercase hexadecimal.
    #[arg(long)]
    trusted_key: String,
    /// New private JSONL transcript, including original authenticated messages.
    #[arg(long)]
    output: PathBuf,
    /// Closed private transcript from an earlier observer of the same regional declaration.
    #[arg(long, requires = "resume_sha256")]
    resume_from: Option<PathBuf>,
    /// Independently retained SHA-256 of the complete previous transcript.
    #[arg(long, requires = "resume_from")]
    resume_sha256: Option<String>,
    /// Reverify the signed prefix of an interrupted regional transcript before resuming.
    #[arg(long, requires_all = ["resume_from", "resume_sha256"])]
    recover_interrupted: bool,
    /// Follow one authenticated regional successor at this operator-selected local endpoint.
    #[arg(long)]
    follow_regional_successor: Option<String>,
    /// Exact zero-based cut at which to begin a recorded policy replay.
    #[arg(long, requires = "recorded_policy_epoch", conflicts_with_all = ["resume_from", "follow_regional_successor"])]
    recorded_policy_cut: Option<u32>,
    /// Pin the recorded policy archive's signed stream epoch.
    #[arg(long, requires = "recorded_policy_cut")]
    recorded_policy_epoch: Option<String>,
    /// Finish after this many coherent signed snapshots or advancing deltas.
    #[arg(long, default_value_t=1, value_parser=clap::value_parser!(u32).range(1..=4096))]
    maximum_updates: u32,
    #[arg(long, default_value_t=3, value_parser=clap::value_parser!(u32).range(1..=i64::from(MAX_SESSIONS)))]
    maximum_sessions: u32,
    #[arg(long,default_value_t=30_000,value_parser=clap::value_parser!(u64).range(100..=600_000))]
    deadline_millis: u64,
    #[arg(long,default_value_t=67_108_864,value_parser=clap::value_parser!(u64).range(8192..=MAX_TRANSCRIPT_BYTES))]
    maximum_output_bytes: u64,
}

struct Transcript {
    file: File,
    bytes: u64,
    limit: u64,
    exhausted: bool,
    write_failed: bool,
}
impl Transcript {
    fn record(&mut self, row: &Value, terminal: bool) -> Result<()> {
        let mut bytes = serde_json::to_vec(row)?;
        bytes.push(b'\n');
        let next = self
            .bytes
            .checked_add(u64::try_from(bytes.len())?)
            .context("transcript length")?;
        let budget = if terminal {
            self.limit
        } else {
            self.limit - FOOTER_BYTES as u64
        };
        if next > budget {
            self.exhausted = true;
            bail!("shadow receiver transcript byte ceiling");
        }
        self.file
            .write_all(&bytes)
            .inspect_err(|_| self.write_failed = true)?;
        self.bytes = next;
        Ok(())
    }
}

const LIMITS: Limits = Limits {
    maximum_message_bytes: DEFAULT_MAX_FRAME_BYTES as u64,
    maximum_snapshot_products: 10_000,
    maximum_delta_changes: 1024,
    maximum_waveform_viewport_samples: 262_144,
    journal_capacity: 100_000,
    maximum_monitored_sites: 32,
};

fn receive_clock(clock: &SystemClock) -> Result<ReceiveClock> {
    let reading = clock.now()?;
    Ok(ReceiveClock {
        utc: ProtocolTimestamp::from_utc(reading.utc.utc()),
        monotonic: reading.monotonic,
    })
}

#[cfg(windows)]
async fn connect(endpoint: &str) -> Result<tokio::net::windows::named_pipe::NamedPipeClient> {
    ensure!(
        endpoint.starts_with(r"\\.\pipe\"),
        "expected a local Windows named pipe"
    );
    Ok(tokio::net::windows::named_pipe::ClientOptions::new().open(endpoint)?)
}
#[cfg(unix)]
async fn connect(endpoint: &str) -> Result<tokio::net::UnixStream> {
    ensure!(
        std::path::Path::new(endpoint).is_absolute(),
        "expected an absolute local Unix socket path"
    );
    Ok(tokio::net::UnixStream::connect(endpoint).await?)
}

fn decision_cut(reducer: &ClientReducer) -> Result<Vec<Value>> {
    let mut cuts = Vec::new();
    for envelope in reducer.current_of_kind(ProductKind::ExperimentalDecision) {
        if envelope.payload_schema_version != PREVIEW_SCHEMA {
            continue;
        }
        let preview: PolicyPreview = serde_json::from_value(envelope.payload.clone())?;
        ensure!(
            envelope.lifecycle == Lifecycle::Active
                && envelope.product_id.as_str() == preview.product_id
                && envelope.revision.get() == preview.revision
                && envelope.producer.configuration_sha256.to_hex() == preview.configuration_sha256
                && envelope.created_utc == envelope.effective_utc
                && envelope.effective_utc.unix_nanos() == preview.evaluated_unix_nanos
                && envelope.expiry_utc.is_none(),
            "policy preview envelope identity or audit time mismatch"
        );
        let owner = preview.recorded_owner()?;
        let suffix = preview
            .product_id
            .strip_prefix("site-policy-preview/")
            .context("preview authority")?;
        let id = OpaqueId::new(
            "evaluation history",
            format!("site-policy-evaluations/{suffix}"),
        )?;
        let companion = reducer.get(&id);
        let matched = companion.filter(|p| {
            p.payload_schema_version == EVALUATIONS_SCHEMA
                && p.payload["preview_revision"].as_u64() == Some(preview.revision)
        });
        let custody = match (owner.as_ref(), matched) {
            (Some(_), Some(original)) => {
                let history = EvaluationHistory::from_envelope(original, &preview)?;
                if history.missing_evaluation_sha256.is_empty() {
                    "complete"
                } else {
                    "missing_evaluations"
                }
            }
            (Some(_), None) => "awaiting_matching_history",
            (None, _) => "unevaluated",
        };
        let heads:Vec<_>=owner.as_ref().into_iter().flat_map(|o|o.records()).map(|r|json!({
            "identity":r.identity,"state":r.state,"action":r.action,"cause":r.cause,
            "recorded_generated_at_monotonic":r.generated_at_monotonic,
            "recorded_expires_at_monotonic":r.expires_at_monotonic,"recorded_clock_epoch_sha256":r.clock_epoch_sha256
        })).collect();
        cuts.push(json!({"product_id":envelope.product_id,"revision":envelope.revision,"recorded_replay_nanos":preview.evaluated_replay_nanos,
            "recorded_unix_nanos":preview.evaluated_unix_nanos,"evaluation_custody":custody,"recorded_heads":heads,"recorded_history":preview.history,"dropped_history_records":preview.dropped_history_records}));
    }
    Ok(cuts)
}

fn acknowledged_decision_cut(reducer: &ClientReducer, mode: BackendMode) -> Result<Option<Value>> {
    let id = OpaqueId::new("decision authority", "decision.owner")?;
    let Some(envelope) = reducer.get(&id) else {
        return Ok(None);
    };
    let regional_final = mode == BackendMode::LiveShadow
        && envelope.lifecycle == Lifecycle::Final
        && (matches!(
            envelope.status_reason.as_deref(),
            Some("upstream_closed" | "upstream_lost")
        ) || is_regional_clock_recovery(envelope));
    ensure!(
        envelope.product_kind == ProductKind::DiagnosticEvent
            && envelope.payload_schema_version == DECISION_VIEW_SCHEMA
            && (envelope.lifecycle == Lifecycle::Active || regional_final)
            && envelope.expiry_utc.is_none(),
        "invalid signed decision owner envelope"
    );
    let view: DecisionView = serde_json::from_value(envelope.payload.clone())?;
    ensure!(
        view.mode == mode,
        "signed decision mode differs from authenticated hello"
    );
    let owner = view.recorded_owner()?;
    ensure!(
        !regional_final
            || owner
                .as_ref()
                .is_some_and(|owner| owner.records().all(|record| record.state.is_terminal())),
        "signed final regional decision owner still has active or unavailable records"
    );
    Ok(Some(json!({
        "product_id": envelope.product_id,
        "revision": envelope.revision,
        "publication_lifecycle": envelope.lifecycle,
        "status_reason": envelope.status_reason,
        "scope": view.scope,
        "authority_sha256": view.authority_sha256,
        "registration_sha256": view.registration_sha256,
        "acknowledged_head": view.acknowledged_head,
        "checkpoint_sha256": view.checkpoint_sha256,
        "storage_faulted": view.storage_faulted,
        "lease_clock_faulted": view.lease_clock_faulted,
        "recorded_records": owner.as_ref().map(|owner| owner.records().collect::<Vec<_>>()),
        "current_leases_evaluated": view.current_leases_evaluated,
        "warning_capability": false,
    })))
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct LastCut {
    service: OpaqueId,
    epoch: OpaqueId,
    regional_declaration: Option<Sha256Hex>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    successor_declaration: Option<Sha256Hex>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    decision_authority: Option<eew_domain::ContentHash>,
    sequence: eew_protocol::Sequence,
    policy_digest: [u8; 32],
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RegionalResume {
    trusted_key_sha256: Sha256Hex,
    cut: LastCut,
}

fn resume_cut(path: &Path, expected: Sha256Hex, key: Sha256Hex) -> Result<LastCut> {
    let file = File::open(path).context("open prior private receiver transcript")?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.len() <= MAX_TRANSCRIPT_BYTES,
        "prior receiver transcript is not a bounded regular file"
    );
    let mut reader = file.take(MAX_TRANSCRIPT_BYTES + 1);
    let mut digest = Sha256::new();
    let mut tail = Vec::with_capacity(FOOTER_BYTES);
    let mut buffer = [0; 16 * 1024];
    loop {
        let count = reader.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        let chunk = &buffer[..count];
        digest.update(chunk);
        let keep = FOOTER_BYTES.saturating_sub(count);
        tail.drain(..tail.len().saturating_sub(keep));
        tail.extend_from_slice(&chunk[count.saturating_sub(FOOTER_BYTES)..]);
    }
    ensure!(reader.limit() > 0, "prior receiver transcript byte ceiling");
    ensure!(
        format!("{:x}", digest.finalize()) == expected.to_hex(),
        "prior receiver transcript SHA-256 mismatch"
    );
    let footer = tail
        .strip_suffix(b"\n")
        .and_then(|bytes| bytes.rsplit(|byte| *byte == b'\n').next())
        .context("prior receiver transcript has no complete footer")?;
    let footer: Value =
        serde_json::from_slice(footer).context("parse prior receiver transcript footer")?;
    ensure!(
        footer["record_type"] == "receiver_stopped"
            && footer["state_updates"]
                .as_u64()
                .is_some_and(|count| count > 0),
        "prior receiver transcript has no closed adopted state"
    );
    let RegionalResume {
        trusted_key_sha256,
        cut,
    } = serde_json::from_value(footer["regional_resume"].clone())
        .context("missing prior regional continuity state")?;
    ensure!(trusted_key_sha256 == key, "prior receiver key pin mismatch");
    let declaration = regional_decision_declaration(BackendMode::LiveShadow, &cut.epoch)
        .map_err(anyhow::Error::msg)?;
    ensure!(
        declaration.is_some() && cut.regional_declaration == declaration,
        "invalid prior regional declaration binding"
    );
    Ok(cut)
}

impl LastCut {
    fn read(reducer: &ClientReducer, mode: BackendMode) -> Result<Self> {
        let epoch = reducer.stream_epoch().context("missing stream epoch")?;
        let regional_declaration =
            regional_decision_declaration(mode, epoch).map_err(anyhow::Error::msg)?;
        let mut digest = Sha256::new();
        let mut successor_declaration = None;
        let mut decision_authority = None;
        for envelope in reducer.products().into_iter().filter(|p| {
            p.product_kind == ProductKind::ExperimentalDecision
                || p.payload_schema_version == DECISION_VIEW_SCHEMA
        }) {
            if envelope.payload_schema_version == DECISION_VIEW_SCHEMA {
                ensure!(
                    regional_declaration
                        .is_none_or(|pin| envelope.producer.configuration_sha256 == pin),
                    "signed regional decision owner differs from the declaration-bound epoch"
                );
                if regional_declaration.is_some()
                    && envelope.product_id.as_str() == "decision.owner"
                {
                    decision_authority = Some(serde_json::from_value(
                        envelope.payload["authority_sha256"].clone(),
                    )?);
                }
                if let Some(link) =
                    regional_successor_declaration(envelope).map_err(anyhow::Error::msg)?
                {
                    ensure!(
                        regional_declaration.is_some()
                            && regional_declaration != Some(link)
                            && successor_declaration.replace(link).is_none(),
                        "invalid successor for the signed regional declaration"
                    );
                }
            }
            serde_json::to_writer(&mut digest, envelope)?;
            digest.update([0]);
        }
        Ok(Self {
            service: reducer
                .service_instance_id()
                .context("missing service identity")?
                .clone(),
            epoch: epoch.clone(),
            regional_declaration,
            successor_declaration,
            decision_authority,
            sequence: reducer.applied_sequence(),
            policy_digest: digest.finalize().into(),
        })
    }
    fn relation(
        &self,
        prior: Option<&Self>,
        snapshot: bool,
        successor: Option<Sha256Hex>,
        recorded_epoch: Option<&OpaqueId>,
    ) -> Result<&'static str> {
        let Some(prior) = prior else {
            return Ok("initial_snapshot");
        };
        if let Some(successor) = successor
            && prior.regional_declaration != Some(successor)
        {
            ensure!(
                snapshot
                    && prior.successor_declaration == Some(successor)
                    && self.regional_declaration == Some(successor)
                    && self.sequence != eew_protocol::Sequence::ORIGIN
                    && prior
                        .decision_authority
                        .zip(self.decision_authority)
                        .is_some_and(|(old, new)| old != new),
                "signed regional successor does not extend its authenticated retirement"
            );
            return Ok(LINKED_SUCCESSOR);
        }
        if self.service != prior.service || self.epoch != prior.epoch {
            ensure!(snapshot, "new authority requires a snapshot");
            // Both the regional declaration and a pinned archive epoch bind
            // immutable cuts across relay process restarts.
            let same_archive =
                recorded_epoch.is_some_and(|epoch| epoch == &self.epoch && epoch == &prior.epoch);
            if !same_archive
                && (self.regional_declaration.is_none()
                    || self.regional_declaration != prior.regional_declaration)
            {
                return Ok("new_authority_snapshot");
            }
        }
        ensure!(
            self.sequence >= prior.sequence,
            "same-authority logical cut moved backwards"
        );
        if self.sequence == prior.sequence {
            ensure!(
                self.policy_digest == prior.policy_digest,
                "conflicting policy at the same logical cut"
            );
            return Ok("same_cut_reconstructed");
        }
        Ok(if snapshot {
            "later_snapshot"
        } else {
            "advancing_delta"
        })
    }
}
struct SessionReducer {
    reducer: ClientReducer,
    identity: Option<(OpaqueId, OpaqueId, BackendMode)>,
}

impl SessionReducer {
    fn new() -> Self {
        Self {
            reducer: ClientReducer::new(LIMITS),
            identity: None,
        }
    }

    fn mode(&self) -> Result<BackendMode> {
        self.identity
            .as_ref()
            .map(|(_, _, mode)| *mode)
            .context("missing authenticated server mode")
    }

    fn apply(
        &mut self,
        request: &SignedSessionRequest,
        message: &LogicalMessage,
        required_declaration: Option<Sha256Hex>,
    ) -> Result<Option<LastCut>> {
        let mut adopted = false;
        match message {
            LogicalMessage::ServerHello(hello) if self.identity.is_none() => {
                hello.validate()?;
                ensure!(
                    request.hello.selects(hello)
                        && hello.selected_protocol_version == PROTOCOL_VERSION,
                    "unsupported signed server version"
                );
                if let Some(expected) = required_declaration {
                    ensure!(
                        regional_decision_declaration(hello.mode, &hello.stream_epoch)
                            .map_err(anyhow::Error::msg)?
                            == Some(expected),
                        "signed server differs from the resumed regional declaration"
                    );
                }
                self.identity = Some((
                    hello.service_instance_id.clone(),
                    hello.stream_epoch.clone(),
                    hello.mode,
                ));
            }
            LogicalMessage::Snapshot(snapshot) => {
                ensure!(
                    self.identity
                        .as_ref()
                        .is_some_and(|(instance, epoch, mode)| instance
                            == &snapshot.service_instance_id
                            && epoch == &snapshot.stream_epoch
                            && *mode == snapshot.mode),
                    "snapshot differs from authenticated hello"
                );
                ensure!(
                    snapshot.sequence >= self.reducer.applied_sequence(),
                    "snapshot moved backwards"
                );
                self.reducer.apply_snapshot(snapshot)?;
                adopted = true;
            }
            LogicalMessage::Delta(delta) => {
                let prior = self.reducer.applied_sequence();
                self.reducer.apply_delta(delta)?;
                adopted = self.reducer.applied_sequence() != prior;
            }
            _ => bail!("unexpected message in read-only signed shadow session"),
        }
        let mode = self.mode()?;
        adopted
            .then(|| LastCut::read(&self.reducer, mode))
            .transpose()
    }
}

struct Observer<'a> {
    options: &'a Options,
    transcript: Transcript,
    clock: SystemClock,
    pin: TrustedBackendKey,
    deadline: Instant,
    sessions: u32,
    updates: u32,
    last_cut: Option<LastCut>,
    resume_declaration: Option<Sha256Hex>,
    successor_declaration: Option<Sha256Hex>,
    recorded_policy_next: Option<RecordedPolicyStart>,
}
impl Observer<'_> {
    async fn session<S: AsyncRead + AsyncWrite + Unpin>(&mut self, mut stream: S) -> Result<()> {
        let at = receive_clock(&self.clock)?;
        let build = BuildIdentity {
            build_id: OpaqueId::new("build_id", "eewctl.shadow-receiver")?,
            commit_sha: "0".repeat(40),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            target: std::env::consts::ARCH.to_owned(),
            dirty: true,
        };
        let mut hello = client_hello(
            "eewctl.shadow-receiver",
            build,
            at.utc,
            u64::from(DEFAULT_MAX_FRAME_BYTES),
        )?;
        hello.supported_product_schema_versions.extend([
            PREVIEW_SCHEMA.to_owned(),
            EVALUATIONS_SCHEMA.to_owned(),
            DECISION_VIEW_SCHEMA.to_owned(),
        ]);
        let mut request = SignedSessionRequest::new(hello)?;
        request.recorded_policy_start = self.recorded_policy_next.clone();
        let mut verifier = SignedReceiver::new(
            vec![self.pin.clone()],
            request.session_nonce,
            DEFAULT_MAX_FRAME_BYTES,
        )?;
        self.transcript.record(
            &json!({"record_type":"session_request","session":self.sessions,"request":request}),
            false,
        )?;
        timeout_at(
            self.deadline,
            write_frame(&mut stream, &request, DEFAULT_MAX_FRAME_BYTES),
        )
        .await??;
        let mut state = SessionReducer::new();
        let mut expires = self.deadline.min(Instant::now() + Duration::from_secs(5));
        let mut duplicates = 0_u32;
        while self.updates < self.options.maximum_updates {
            let signed: SignedMessage = timeout_at(
                expires,
                read_frame(&mut stream, signed_frame_limit(DEFAULT_MAX_FRAME_BYTES)?),
            )
            .await
            .context("signed receive deadline or transport lease expired")??;
            let receipt = receive_clock(&self.clock)?;
            let message = match verifier.verify(&signed, receipt)? {
                VerifiedMessage::New(value) => {
                    duplicates = 0;
                    *value
                }
                VerifiedMessage::Duplicate => {
                    duplicates += 1;
                    ensure!(
                        duplicates <= MAX_CONSECUTIVE_RETRIES,
                        "consecutive signed retry limit"
                    );
                    self.transcript.record(&json!({"record_type":"duplicate","session":self.sessions,"signed_sequence":signed.sequence,
                        "receipt_utc":receipt.utc,"receipt_monotonic":receipt.monotonic}),false)?;
                    continue;
                }
            };
            let expected = self.successor_declaration.or(self.resume_declaration);
            if let Some(next) = &self.recorded_policy_next {
                match &message {
                    LogicalMessage::ServerHello(hello) => ensure!(
                        hello.mode == BackendMode::ArchiveReplay
                            && hello.stream_epoch == next.stream_epoch,
                        "signed server differs from the pinned recorded policy archive"
                    ),
                    LogicalMessage::Snapshot(snapshot) => ensure!(
                        snapshot
                            .message_id
                            .as_str()
                            .starts_with(&format!("policy.row.{}.after.", next.cut)),
                        "signed snapshot differs from the requested recorded policy cut"
                    ),
                    LogicalMessage::Delta(delta) => ensure!(
                        delta.changes.is_empty() && delta.previous_sequence == delta.sequence,
                        "recorded policy replay can only advance with an exact snapshot"
                    ),
                    _ => {}
                }
            }
            let next_cut = state.apply(&request, &message, expected)?;
            let adopted = next_cut.is_some();
            let mode = state.mode()?;
            let relation = next_cut
                .as_ref()
                .map(|cut| {
                    cut.relation(
                        self.last_cut.as_ref(),
                        matches!(message, LogicalMessage::Snapshot(_)),
                        self.successor_declaration,
                        self.recorded_policy_next
                            .as_ref()
                            .map(|next| &next.stream_epoch),
                    )
                })
                .transpose()?;
            let decisions = if adopted {
                decision_cut(&state.reducer)?
            } else {
                Vec::new()
            };
            let owner = if adopted {
                acknowledged_decision_cut(&state.reducer, mode)?
            } else {
                None
            };
            let completed = receive_clock(&self.clock)?;
            completed.validate_window(signed.issued_utc, signed.expires_utc, Some(receipt))?;
            let remaining = u64::try_from(
                i128::from(signed.expires_utc.unix_nanos())
                    - i128::from(completed.utc.unix_nanos()),
            )?;
            expires = self
                .deadline
                .min(Instant::now() + Duration::from_nanos(remaining));
            let mut row = json!({"record_type":"authenticated_message","session":self.sessions,
                "receipt_utc":receipt.utc, "receipt_monotonic":receipt.monotonic,"admission_utc":completed.utc,
                "admission_monotonic":completed.monotonic,"wire":signed,"adopted":adopted,"logical_sequence":state.reducer.applied_sequence(),
                "continuity":relation,"recorded_policy":decisions});
            if let Some(owner) = owner {
                row["acknowledged_decision"] = owner;
            }
            self.transcript.record(&row, false)?;
            if let Some(cut) = next_cut {
                // Progress only after the complete authenticated transcript row
                // has been written. A failed session requests the same next cut.
                self.updates += 1;
                if let Some(next) = &mut self.recorded_policy_next {
                    next.cut += 1;
                }
                let linked = cut.successor_declaration;
                self.last_cut = Some(cut);
                if self.options.follow_regional_successor.is_some()
                    && self.successor_declaration.is_none()
                    && let Some(linked) = linked
                {
                    self.successor_declaration = Some(linked);
                    return Ok(());
                }
            }
        }
        Ok(())
    }
}

pub(crate) async fn run(options: &Options) -> Result<Value> {
    ensure!(
        options.follow_regional_successor.is_none()
            || (options.maximum_updates >= 2 && options.maximum_sessions >= 2),
        "following a regional successor requires at least two updates and two sessions"
    );
    let pin = TrustedBackendKey::from_hex(&options.trusted_key)?;
    let recorded_policy_start = options
        .recorded_policy_cut
        .zip(options.recorded_policy_epoch.as_ref())
        .map(|(cut, epoch)| {
            cut.checked_add(options.maximum_updates)
                .context("recorded policy cut range overflow")?;
            Ok::<_, anyhow::Error>(RecordedPolicyStart {
                cut,
                stream_epoch: OpaqueId::new("stream_epoch", epoch.clone())?,
            })
        })
        .transpose()?;
    let resume_sha256 = options
        .resume_sha256
        .as_deref()
        .map(Sha256Hex::parse)
        .transpose()
        .map_err(anyhow::Error::msg)?;
    let (last_cut, recovered_prefix) = match options.resume_from.as_deref().zip(resume_sha256) {
        Some((path, expected)) if options.recover_interrupted => {
            let (cut, summary) = recovery::read_prefix(path, expected, &pin)?;
            (Some(cut), Some(summary))
        }
        Some((path, expected)) => (Some(resume_cut(path, expected, pin.identity())?), None),
        None => (None, None),
    };
    let resume_declaration = last_cut.as_ref().and_then(|cut| cut.regional_declaration);
    let endpoint = match &options.endpoint {
        Some(endpoint) => endpoint.clone(),
        None => eew_backend::local_endpoint::default_endpoint()?,
    };
    let mut open = OpenOptions::new();
    open.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.mode(0o600);
    }
    let file = open
        .open(&options.output)
        .context("create new private receiver transcript")?;
    let mut observer = Observer {
        options,
        transcript: Transcript {
            file,
            bytes: 0,
            limit: options.maximum_output_bytes,
            exhausted: false,
            write_failed: false,
        },
        clock: SystemClock::new(),
        pin,
        deadline: Instant::now() + Duration::from_millis(options.deadline_millis),
        sessions: 0,
        updates: 0,
        last_cut,
        resume_declaration,
        successor_declaration: None,
        recorded_policy_next: recorded_policy_start,
    };
    let mut started = json!({"record_type":"receiver_started","trusted_public_key":options.trusted_key,
        "clock_boundary":"signed transport freshness on receiver host clocks; decision states retain their original audit clocks",
        "warning_capability":false,"protective_action_capability":false});
    if let Some(expected) = resume_sha256 {
        started["resumed_transcript_sha256"] = json!(expected);
    }
    if let Some(summary) = recovered_prefix {
        started["recovered_interrupted_prefix"] = serde_json::to_value(summary)?;
    }
    if options.follow_regional_successor.is_some() {
        started["follow_regional_successor"] = json!(true);
    }
    if let Some(start) = &observer.recorded_policy_next {
        started["recorded_policy_start"] = serde_json::to_value(start)?;
    }
    observer.transcript.record(&started, false)?;
    let mut last_error = None;
    while observer.sessions < options.maximum_sessions
        && Instant::now() < observer.deadline
        && observer.updates < options.maximum_updates
    {
        observer.sessions += 1;
        let selected = match (
            observer.successor_declaration,
            &options.follow_regional_successor,
        ) {
            (Some(_), Some(successor)) => successor,
            _ => &endpoint,
        };
        let result = match timeout_at(observer.deadline, connect(selected)).await {
            Ok(Ok(stream)) => observer.session(stream).await,
            Ok(Err(error)) => Err(error),
            Err(error) => Err(error.into()),
        };
        if let Err(error) = result {
            if observer.transcript.write_failed {
                return Err(error.context("receiver transcript write failed"));
            }
            let reason = format!("{error:#}").chars().take(500).collect::<String>();
            last_error = Some(reason.clone());
            if observer.transcript.exhausted {
                break;
            }
            if let Err(error)=observer.transcript.record(&json!({"record_type":"session_unavailable","session":observer.sessions,"reason":reason}),false) {
                if observer.transcript.exhausted {last_error=Some(error.to_string());break;}
                return Err(error);
            }
            if observer.sessions < options.maximum_sessions {
                tokio::time::sleep_until(
                    observer
                        .deadline
                        .min(Instant::now() + Duration::from_millis(100)),
                )
                .await;
            }
        }
    }
    let successor_status =
        options
            .follow_regional_successor
            .as_ref()
            .map(|_| match observer.successor_declaration {
                Some(expected)
                    if observer
                        .last_cut
                        .as_ref()
                        .and_then(|cut| cut.regional_declaration)
                        == Some(expected) =>
                {
                    "adopted"
                }
                Some(_) => "awaiting_linked_snapshot",
                None => "awaiting_signed_retirement",
            });
    let complete = observer.updates == options.maximum_updates
        && successor_status.is_none_or(|status| status == "adopted");
    let mut summary = json!({"record_type":"receiver_stopped","sessions":observer.sessions,"state_updates":observer.updates,
        "requested_updates":options.maximum_updates,"complete":complete,"last_session_failure":last_error,
        "warning_capability":false,"protective_action_capability":false});
    if let Some(next) = &observer.recorded_policy_next {
        summary["recorded_policy_next"] = serde_json::to_value(next)?;
    }
    if observer.updates > 0
        && let Some(cut) = observer.last_cut
        && cut.regional_declaration.is_some()
    {
        summary["regional_resume"] = json!(RegionalResume {
            trusted_key_sha256: observer.pin.identity(),
            cut,
        });
    }
    if let Some(status) = successor_status {
        summary["regional_successor_status"] = json!(status);
    }
    observer.transcript.record(&summary, true)?;
    observer.transcript.file.sync_all()?;
    ensure!(
        complete,
        "signed receiver ended before the requested cut count: {summary}"
    );
    Ok(summary)
}
