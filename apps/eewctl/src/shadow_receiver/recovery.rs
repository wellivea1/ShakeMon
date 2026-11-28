//! Clock-free recovery of the last cut from an externally pinned interrupted transcript.

use super::{
    DEFAULT_MAX_FRAME_BYTES, LINKED_SUCCESSOR, LastCut, MAX_CONSECUTIVE_RETRIES, MAX_SESSIONS,
    MAX_TRANSCRIPT_BYTES, SessionReducer, acknowledged_decision_cut, decision_cut,
};
use anyhow::{Context, Result, bail, ensure};
use eew_domain::MonotonicTimestamp;
use eew_protocol::{
    BackendMode, LogicalMessage, ProtocolTimestamp, Sequence, Sha256Hex,
    signed::{
        ReceiveClock, SignedMessage, SignedReceiver, SignedSessionRequest, TrustedBackendKey,
        VerifiedMessage,
    },
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{BufRead, BufReader, Read},
    path::Path,
};

// The transcript includes the signed frame plus decoded policy audit fields.
// Independently bound a complete physical row and the entire input.
const MAX_ROW_BYTES: u64 = 4 * DEFAULT_MAX_FRAME_BYTES as u64 + 65_536;

#[derive(Deserialize)]
#[serde(tag = "record_type", rename_all = "snake_case")]
enum Entry {
    ReceiverStarted {
        trusted_public_key: String,
        #[serde(default)]
        follow_regional_successor: bool,
    },
    SessionRequest {
        session: u32,
        request: Box<SignedSessionRequest>,
    },
    AuthenticatedMessage {
        session: u32,
        receipt_utc: ProtocolTimestamp,
        receipt_monotonic: MonotonicTimestamp,
        admission_utc: ProtocolTimestamp,
        admission_monotonic: MonotonicTimestamp,
        wire: Box<SignedMessage>,
        adopted: bool,
        logical_sequence: Sequence,
    },
    Duplicate {
        session: u32,
        signed_sequence: String,
    },
    SessionUnavailable {
        session: u32,
    },
    ReceiverStopped,
}

struct Session {
    request: SignedSessionRequest,
    verifier: SignedReceiver,
    state: SessionReducer,
    last_signature_sequence: Option<String>,
    duplicates: u32,
}

impl Session {
    fn new(request: SignedSessionRequest, key: &TrustedBackendKey) -> Result<Self> {
        request.validate()?;
        let verifier = SignedReceiver::new(
            vec![key.clone()],
            request.session_nonce,
            DEFAULT_MAX_FRAME_BYTES,
        )?;
        Ok(Self {
            request,
            verifier,
            state: SessionReducer::new(),
            last_signature_sequence: None,
            duplicates: 0,
        })
    }
}

#[derive(Default)]
struct Prefix {
    started: bool,
    session_number: u32,
    active: Option<Session>,
    last: Option<LastCut>,
    signed_messages: u64,
    follow_successor: bool,
    successor_followed: bool,
}

impl Prefix {
    fn session(&mut self, number: u32) -> Result<&mut Session> {
        ensure!(
            number == self.session_number,
            "prior signed record belongs to a different session"
        );
        self.active
            .as_mut()
            .context("prior signed record has no session request")
    }

    fn apply(&mut self, entry: Entry, key: &TrustedBackendKey) -> Result<()> {
        ensure!(
            self.started || matches!(&entry, Entry::ReceiverStarted { .. }),
            "interrupted transcript has no receiver header"
        );
        match entry {
            Entry::ReceiverStarted {
                trusted_public_key,
                follow_regional_successor,
            } => {
                ensure!(
                    !self.started && &TrustedBackendKey::from_hex(&trusted_public_key)? == key,
                    "prior receiver key pin mismatch or repeated receiver header"
                );
                self.started = true;
                self.follow_successor = follow_regional_successor;
            }
            Entry::SessionRequest { session, request } => {
                ensure!(
                    (self.session_number + 1..=MAX_SESSIONS).contains(&session),
                    "prior session request is out of order"
                );
                self.active = Some(Session::new(*request, key)?);
                self.session_number = session;
            }
            Entry::SessionUnavailable { session } => {
                ensure!(
                    (self.session_number.max(1)..=MAX_SESSIONS).contains(&session),
                    "prior failed session is out of order"
                );
                self.active = None;
                self.session_number = session;
            }
            Entry::Duplicate {
                session,
                signed_sequence,
            } => {
                let active = self.session(session)?;
                // Duplicate audit rows carry no signed frame and advance no state.
                active.duplicates += 1;
                ensure!(
                    active.last_signature_sequence.as_ref() == Some(&signed_sequence)
                        && active.duplicates <= MAX_CONSECUTIVE_RETRIES,
                    "invalid prior duplicate record"
                );
            }
            Entry::AuthenticatedMessage {
                session,
                receipt_utc,
                receipt_monotonic,
                admission_utc,
                admission_monotonic,
                wire,
                adopted,
                logical_sequence,
            } => {
                let successor = self.last.as_ref().and_then(|cut| {
                    if self.follow_successor && !self.successor_followed {
                        cut.successor_declaration
                    } else {
                        None
                    }
                });
                let declaration = successor
                    .or_else(|| self.last.as_ref().and_then(|cut| cut.regional_declaration));
                let active = self.session(session)?;
                let receipt = ReceiveClock {
                    utc: receipt_utc,
                    monotonic: receipt_monotonic,
                };
                let VerifiedMessage::New(message) = active.verifier.verify(&wire, receipt)? else {
                    bail!("prior authenticated record repeats a signed frame");
                };
                ReceiveClock {
                    utc: admission_utc,
                    monotonic: admission_monotonic,
                }
                .validate_window(
                    wire.issued_utc,
                    wire.expires_utc,
                    Some(receipt),
                )?;
                let cut = active.state.apply(&active.request, &message, declaration)?;
                let mode = active.state.mode()?;
                ensure!(
                    mode == BackendMode::LiveShadow
                        && adopted == cut.is_some()
                        && logical_sequence == active.state.reducer.applied_sequence(),
                    "prior signed record differs from its adopted regional state"
                );
                if cut.is_some() {
                    decision_cut(&active.state.reducer)?;
                    acknowledged_decision_cut(&active.state.reducer, mode)?;
                }
                active.last_signature_sequence = Some(wire.sequence);
                active.duplicates = 0;
                if let Some(cut) = cut {
                    ensure!(
                        cut.regional_declaration.is_some(),
                        "prior signed state has no regional declaration"
                    );
                    let relation = cut.relation(
                        self.last.as_ref(),
                        matches!(*message, LogicalMessage::Snapshot(_)),
                        successor,
                        None,
                    )?;
                    if relation == LINKED_SUCCESSOR {
                        self.successor_followed = true;
                    }
                    self.last = Some(cut);
                }
                self.signed_messages += 1;
            }
            Entry::ReceiverStopped => bail!("prior transcript is closed; use normal resume"),
        }
        Ok(())
    }
}

#[derive(Serialize)]
pub(super) struct Summary {
    complete_records: u64,
    reverified_signed_messages: u64,
    withheld_tail_bytes: u64,
    authenticated_cut: Sequence,
    closure: &'static str,
}

pub(super) fn read_prefix(
    path: &Path,
    expected: Sha256Hex,
    key: &TrustedBackendKey,
) -> Result<(LastCut, Summary)> {
    let file = File::open(path).context("open prior private receiver transcript")?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.len() <= MAX_TRANSCRIPT_BYTES,
        "prior receiver transcript is not a bounded regular file"
    );
    let mut reader = BufReader::new(file.take(MAX_TRANSCRIPT_BYTES + 1));
    let mut digest = Sha256::new();
    let mut prefix = Prefix::default();
    let mut line = Vec::new();
    let mut complete = 0;
    let mut withheld = 0;
    loop {
        line.clear();
        let count = reader
            .by_ref()
            .take(MAX_ROW_BYTES + 1)
            .read_until(b'\n', &mut line)?;
        if count == 0 {
            break;
        }
        ensure!(
            count as u64 <= MAX_ROW_BYTES,
            "prior receiver transcript row ceiling"
        );
        digest.update(&line);
        if !line.ends_with(b"\n") {
            withheld = count as u64;
            break;
        }
        complete += 1;
        let entry = serde_json::from_slice(&line)
            .with_context(|| format!("decode prior receiver transcript row {complete}"))?;
        prefix
            .apply(entry, key)
            .with_context(|| format!("reverify prior receiver transcript row {complete}"))?;
    }
    ensure!(
        reader.get_ref().limit() > 0,
        "prior receiver transcript byte ceiling"
    );
    ensure!(
        format!("{:x}", digest.finalize()) == expected.to_hex(),
        "prior receiver transcript SHA-256 mismatch"
    );
    let cut = prefix
        .last
        .filter(|cut| cut.sequence != Sequence::ORIGIN)
        .context("interrupted transcript has no authenticated regional cut")?;
    let summary = Summary {
        complete_records: complete,
        reverified_signed_messages: prefix.signed_messages,
        withheld_tail_bytes: withheld,
        authenticated_cut: cut.sequence,
        closure: "unconfirmed",
    };
    Ok((cut, summary))
}
