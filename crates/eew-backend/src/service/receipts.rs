//! Bounded small receipts and a separately retiring immutable reply window.
use super::{
    BackendError, BackendService, Command, CommandOutcome, CommandResult, ErrorCategory,
    ProductStore, Recoverability, RevisionJournal, identity,
};
use eew_protocol::OpaqueId;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, VecDeque},
    io::{self, Write},
    sync::Arc,
};

pub(super) const MAX_COMPLETED_COMMANDS: usize = 4096;
const METADATA_BYTES: usize = 4 * 1024 * 1024;
const REPLY_BYTES: usize = 64 * 1024 * 1024;
const VIEWPORT_REPLY_BYTES: usize = 16 * 1024 * 1024;
const VIEWPORT_REPLIES: usize = 16;
const RECEIPT_RESERVE: usize = 64 * 1024;

struct Receipt {
    fingerprint: [u8; 32],
    result: CommandResult,
    reply: Option<Arc<CommandOutcome>>,
    metadata_bytes: usize,
    reply_bytes: usize,
    had_state: bool,
    viewport: bool,
}

pub(super) struct Retry {
    pub same: bool,
    pub had_state: bool,
    pub result: CommandResult,
    pub reply: Option<Arc<CommandOutcome>>,
}

#[derive(Default)]
pub(super) struct Receipts {
    entries: BTreeMap<OpaqueId, Receipt>,
    reply_order: VecDeque<OpaqueId>,
    viewport_order: VecDeque<OpaqueId>,
    viewport_bytes: usize,
    metadata_bytes: usize,
    reply_bytes: usize,
}

impl Receipts {
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }
    #[cfg(test)]
    pub(super) fn contains_key(&self, id: &OpaqueId) -> bool {
        self.entries.contains_key(id)
    }
    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }
    pub(super) fn full(&self) -> bool {
        self.len() >= MAX_COMPLETED_COMMANDS - 2
            || self.metadata_bytes.saturating_add(3 * RECEIPT_RESERVE) > METADATA_BYTES
    }
    pub(super) fn retry(&self, command: &Command) -> Option<Retry> {
        let receipt = self.entries.get(&command.command_id)?;
        Some(Retry {
            had_state: receipt.had_state,
            same: fingerprint(command)? == receipt.fingerprint,
            result: receipt.result.clone(),
            reply: receipt.reply.clone(),
        })
    }
    pub(super) fn remember(&mut self, command: &Command, outcome: &CommandOutcome) {
        let Some(fingerprint) = fingerprint(command) else {
            return;
        };
        if let Some(old) = self.entries.remove(&command.command_id) {
            self.metadata_bytes -= old.metadata_bytes;
            if old.viewport {
                self.viewport_bytes -= old.reply_bytes;
            } else {
                self.reply_bytes -= old.reply_bytes;
            }
            self.reply_order.retain(|id| id != &command.command_id);
            self.viewport_order.retain(|id| id != &command.command_id);
        }
        let metadata_bytes = size(&(fingerprint, &outcome.result));
        // Backend results have bounded identities and a bounded refusal message.
        // Reserve before admitting a mutation, never evict its identity afterward.
        assert!(metadata_bytes <= RECEIPT_RESERVE);
        assert!(self.metadata_bytes.saturating_add(metadata_bytes) <= METADATA_BYTES);
        assert!(self.entries.len() < MAX_COMPLETED_COMMANDS);
        let has_state = outcome.delta.is_some() || outcome.snapshot.is_some();
        let reply_bytes = if has_state {
            size(&(&outcome.result, &outcome.delta, &outcome.snapshot))
        } else {
            0
        };
        let viewport = command.command_type == eew_protocol::CommandType::RequestWaveformViewport;
        let limit = if viewport {
            VIEWPORT_REPLY_BYTES
        } else {
            REPLY_BYTES
        };
        let retain = has_state && reply_bytes <= limit;
        if retain {
            while if viewport {
                self.viewport_bytes.saturating_add(reply_bytes) > limit
                    || self.viewport_order.len() >= VIEWPORT_REPLIES
            } else {
                self.reply_bytes.saturating_add(reply_bytes) > limit
            } {
                let expired = if viewport {
                    self.viewport_order.pop_front()
                } else {
                    self.reply_order.pop_front()
                };
                let Some(expired) = expired else {
                    break;
                };
                if let Some(receipt) = self.entries.get_mut(&expired) {
                    if receipt.viewport {
                        self.viewport_bytes -= receipt.reply_bytes;
                    } else {
                        self.reply_bytes -= receipt.reply_bytes;
                    }
                    receipt.reply_bytes = 0;
                    receipt.reply = None;
                }
            }
        }
        let reply = retain.then(|| Arc::new(outcome.clone()));
        let reply_bytes = if retain { reply_bytes } else { 0 };
        self.metadata_bytes += metadata_bytes;
        if viewport {
            self.viewport_bytes += reply_bytes;
        } else {
            self.reply_bytes += reply_bytes;
        }
        if retain {
            if viewport {
                self.viewport_order.push_back(command.command_id.clone());
            } else {
                self.reply_order.push_back(command.command_id.clone());
            }
        }
        self.entries.insert(
            command.command_id.clone(),
            Receipt {
                fingerprint,
                result: outcome.result.clone(),
                reply,
                metadata_bytes,
                reply_bytes,
                had_state: has_state,
                viewport,
            },
        );
    }
}

// Count encoding without allocating an additional full JSON response buffer.
struct Counter(usize);
impl Write for Counter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 = self
            .0
            .checked_add(bytes.len())
            .ok_or_else(|| io::Error::other("receipt size overflow"))?;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
pub(super) fn size(value: &impl Serialize) -> usize {
    let mut counter = Counter(0);
    if serde_json::to_writer(&mut counter, value).is_err() {
        usize::MAX
    } else {
        counter.0
    }
}

fn fingerprint(command: &Command) -> Option<[u8; 32]> {
    let mut value = serde_json::to_value(command).ok()?;
    let object = value.as_object_mut()?;
    // The existing retry contract ignores only these two attempt fields.
    object.remove("message_id");
    object.remove("generated_utc");
    let value = canonical(value);
    Some(Sha256::digest(serde_json::to_vec(&value).ok()?).into())
}
fn canonical(value: serde_json::Value) -> serde_json::Value {
    use serde_json::Value;
    match value {
        Value::Object(object) => Value::Object(
            object
                .into_iter()
                .collect::<BTreeMap<_, _>>()
                .into_iter()
                .map(|(key, value)| (key, canonical(value)))
                .collect(),
        ),
        Value::Array(array) => Value::Array(array.into_iter().map(canonical).collect()),
        Value::Number(number) if number.is_f64() && number.as_f64() == Some(0.0) => {
            serde_json::json!(0.0)
        }
        other => other,
    }
}

impl BackendService {
    /// Encoded retention accounting for local diagnostics; not an RSS measure.
    #[must_use]
    pub fn retention_stats(&self) -> super::RetentionStats {
        super::RetentionStats {
            journal_product_bytes: self.store.journal().retained_bytes(),
            receipt_metadata_bytes: self.completed.metadata_bytes,
            reply_data_bytes: self.completed.reply_bytes,
            viewport_reply_bytes: self.completed.viewport_bytes,
            viewport_reply_count: self.completed.viewport_order.len(),
            current_viewport_product_bytes: self
                .store
                .products()
                .into_iter()
                .filter(|p| p.product_kind == eew_protocol::ProductKind::WaveformViewport)
                .map(size)
                .sum(),
        }
    }
    pub(super) fn reject_unadmitted(
        &mut self,
        command: &Command,
        category: ErrorCategory,
        reason: &str,
        recovery: Recoverability,
    ) -> CommandOutcome {
        let outcome = self.rejection(command, category, reason, recovery);
        if !self.completed.full() {
            self.remember(command, &outcome);
        }
        outcome
    }

    pub(super) fn retry_command(&mut self, command: &Command) -> Option<CommandOutcome> {
        let retry = self.completed.retry(command)?;
        if !retry.same {
            return Some(self.rejection(
                command,
                ErrorCategory::MalformedMessage,
                "the command identity was already used for different content",
                Recoverability::Fatal,
            ));
        }
        if let Some(reply) = retry.reply {
            // A retry acknowledges the original effect. Re-publishing an old
            // cut after intervening progress would roll a client backward.
            // Include clock-only progress, which need not change sequence.
            let cut = reply
                .snapshot
                .as_ref()
                .map(|s| (&s.stream_epoch, s.sequence, &s.clock))
                .or_else(|| {
                    reply
                        .delta
                        .as_ref()
                        .map(|d| (&d.stream_epoch, d.sequence, &d.clock))
                });
            if cut.is_some_and(|(epoch, sequence, clock)| {
                *epoch == self.stream_epoch
                    && sequence == self.store.sequence()
                    && *clock == self.clock()
            }) {
                return Some((*reply).clone());
            }
        }
        let snapshot = retry.had_state.then(|| self.snapshot());
        Some(CommandOutcome {
            result: retry.result,
            delta: None,
            snapshot,
        })
    }

    pub(super) fn retire_receipt_window(&mut self) -> Result<(), BackendError> {
        let generation = self
            .stream_generation
            .checked_add(1)
            .ok_or(BackendError::StreamEpochExhausted)?;
        let epoch = identity(&format!("{}.{}", self.stream_epoch_prefix, generation))?;
        let journal = RevisionJournal::new(
            self.service_instance_id.clone(),
            epoch.clone(),
            self.limits.journal_capacity as usize,
        )?;
        let candidate = ProductStore::with_initial_products(
            journal,
            self.store.products().into_iter().cloned().collect(),
        )?;
        let old_store = std::mem::replace(&mut self.store, candidate);
        let old_epoch = std::mem::replace(&mut self.stream_epoch, epoch);
        let old = (
            self.stream_generation,
            self.message_counter,
            self.pending_resnapshot,
        );
        self.stream_generation = generation;
        let result = self
            .validate_snapshot_cut()
            .and_then(|()| self.validate_reconstruction_draft());
        if result.is_err() {
            self.store = old_store;
            self.stream_epoch = old_epoch;
            (
                self.stream_generation,
                self.message_counter,
                self.pending_resnapshot,
            ) = old;
        } else {
            // Scientific bodies, policy context, cursor and motor are unchanged.
            self.completed.clear();
            self.pending_resnapshot = true;
        }
        result
    }
}
