//! Admission of verified successor packets at a planned capture boundary.

use std::sync::{Arc, atomic::Ordering};

use anyhow::{Context, Result};
use eew_core::{
    Clock, ClockReading, ComponentInputDisposition, NormalizedWaveformRecord,
    VerifiedCaptureHandoff,
};
use eew_ingest::SequenceDisposition;
use serde_json::json;

use super::{Delivery, StationWorker};

pub(super) const MAX_WAIT_MILLIS: u64 = 5_000;
pub(super) const MAX_HELD_PACKETS: usize = 12;

#[derive(Clone, Copy)]
pub(super) struct Cut {
    pub(super) previous: usize,
    pub(super) next: usize,
    pub(super) observed_at: ClockReading,
}

pub(super) struct PreparedDelivery {
    pub(super) delivery: Delivery,
    pub(super) record: Arc<NormalizedWaveformRecord>,
    pub(super) sequence: SequenceDisposition,
    pub(super) started: ClockReading,
    pub(super) queue_age: u64,
    pub(super) receipt_to_processing: u64,
}

struct Tail {
    grant: usize,
    generation: u64,
    record: Arc<NormalizedWaveformRecord>,
}

struct Pending {
    cut: Cut,
    generation: u64,
    deadline_nanos: u64,
    evidence_ready_at: Option<ClockReading>,
    first_packets: [Option<usize>; 3],
    held: Vec<PreparedDelivery>,
}

pub(super) struct StationHandoff {
    sources: [String; 3],
    tails: [Option<Tail>; 3],
    pending: Option<Pending>,
    wait_millis: u64,
}

impl StationHandoff {
    pub(super) const fn new(sources: [String; 3], wait_millis: u64) -> Self {
        Self {
            sources,
            tails: [None, None, None],
            pending: None,
            wait_millis,
        }
    }

    pub(super) fn selects(&self, source: &str) -> bool {
        self.sources.iter().any(|selected| selected == source)
    }

    fn channel_index(&self, record: &NormalizedWaveformRecord) -> Option<usize> {
        let source = record.admitted_miniseed().source().source().canonical();
        self.sources.iter().position(|selected| selected == source)
    }

    fn prior_tails_match(&self, grant: usize, generation: u64) -> bool {
        let Some(first) = &self.tails[0] else {
            return false;
        };
        self.tails.iter().all(|tail| {
            tail.as_ref().is_some_and(|tail| {
                tail.grant == grant
                    && tail.generation == generation
                    && tail.record.raw_transport().identity().session()
                        == first.record.raw_transport().identity().session()
            })
        })
    }

    pub(super) fn observe(
        &mut self,
        delivery: &Delivery,
        record: &Arc<NormalizedWaveformRecord>,
        disposition: Option<&ComponentInputDisposition>,
    ) {
        let (Some(grant), Some(channel)) = (delivery.grant, self.channel_index(record)) else {
            return;
        };
        if disposition != Some(&ComponentInputDisposition::AcceptedPending) {
            return;
        }
        let end = record.admitted_miniseed().expected_next_sample_time_utc();
        if self.tails[channel].as_ref().is_none_or(|tail| {
            tail.record
                .admitted_miniseed()
                .expected_next_sample_time_utc()
                <= end
        }) {
            self.tails[channel] = Some(Tail {
                grant,
                generation: delivery.generation,
                record: record.clone(),
            });
        }
    }
}

impl StationWorker {
    pub(super) fn fenced_generation(&self) -> u64 {
        self.grant_handoff
            .as_ref()
            .and_then(|handoff| handoff.pending.as_ref())
            .map_or(self.observed_generation, |pending| pending.generation)
    }

    /// Keep the old scientific state only while this exact planned generation is pending.
    pub(super) fn protect_pending_generation(&mut self, generation: u64) -> Result<bool> {
        let Some(handoff) = &mut self.grant_handoff else {
            return Ok(false);
        };
        let Some(pending) = &handoff.pending else {
            return Ok(false);
        };
        if pending.generation == generation {
            return Ok(true);
        }
        let pending = handoff.pending.take().context("pending station handoff")?;
        self.record_grant_handoff(&pending, Some("generation_interrupted"), &[])?;
        for prepared in &pending.held {
            self.withhold_stale_delivery(&prepared.delivery, "pending_grant_handoff");
        }
        Ok(false)
    }

    pub(super) fn clear_grant_tails(&mut self) {
        if let Some(handoff) = &mut self.grant_handoff {
            handoff.tails = [None, None, None];
        }
    }

    pub(super) fn refuse_failed_native_handoff(&mut self) -> Result<()> {
        self.clear_grant_tails();
        self.resolve_grant_handoff(Some("prior_native_state_failed"))
    }

    pub(super) fn begin_grant_handoff(&mut self, cut: Cut) -> Result<()> {
        self.reset_if_needed()?;
        self.resolve_grant_handoff(Some("prior_successor_incomplete"))?;
        if self.authority.failure().is_some() {
            return Ok(());
        }
        let handoff = self
            .grant_handoff
            .as_mut()
            .context("station handoff selection")?;
        let generation = self.observed_generation;
        let successor_generation = generation
            .checked_add(1)
            .context("station handoff generation overflow")?;
        if self
            .generation
            .compare_exchange(
                generation,
                successor_generation,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_err()
        {
            return self.reset_if_needed();
        }
        let eligible = handoff.prior_tails_match(cut.previous, generation);
        let deadline_nanos = cut
            .observed_at
            .monotonic
            .nanos()
            .checked_add(handoff.wait_millis * 1_000_000)
            .context("station handoff deadline overflow")?;
        handoff.pending = Some(Pending {
            cut,
            generation: successor_generation,
            deadline_nanos,
            evidence_ready_at: None,
            first_packets: [None; 3],
            held: Vec::with_capacity(MAX_HELD_PACKETS),
        });
        if !eligible {
            self.resolve_grant_handoff(Some("prior_channel_tails_unavailable"))?;
        }
        Ok(())
    }

    pub(super) fn expire_grant_handoff(&mut self, finish: bool) -> Result<()> {
        let Some(pending) = self
            .grant_handoff
            .as_ref()
            .and_then(|handoff| handoff.pending.as_ref())
        else {
            return Ok(());
        };
        if finish {
            self.resolve_grant_handoff(Some("connection_finished"))?;
        } else if self.clock.now()?.monotonic.nanos() >= pending.deadline_nanos {
            self.resolve_grant_handoff(Some("successor_evidence_deadline"))?;
        }
        Ok(())
    }

    pub(super) fn admit_grant_delivery(&mut self, prepared: PreparedDelivery) -> Result<()> {
        if self.grant_handoff.is_none() {
            return self.process_delivery(prepared, false);
        }
        self.reset_if_needed()?;
        let waiting = self
            .grant_handoff
            .as_ref()
            .is_some_and(|handoff| handoff.pending.is_some());
        self.expire_grant_handoff(false)?;
        let Some(handoff) = &mut self.grant_handoff else {
            return self.process_delivery(prepared, waiting);
        };
        let channel = handoff.channel_index(&prepared.record);
        let Some(pending) = &mut handoff.pending else {
            return self.process_delivery(prepared, waiting);
        };
        if prepared.delivery.connection != self.selected {
            return self.process_delivery(prepared, false);
        }
        if prepared.delivery.grant != Some(pending.cut.next)
            || prepared.delivery.generation != pending.generation
        {
            self.withhold_stale_delivery(&prepared.delivery, "capture_grant_fence");
            return Ok(());
        }
        if pending.held.len() == MAX_HELD_PACKETS {
            self.resolve_grant_handoff(Some("successor_evidence_capacity"))?;
            return self.process_delivery(prepared, true);
        }
        let mut refusal = None;
        for floor in &self.unknown_tail {
            if floor.withholds(&prepared.record)? {
                refusal = Some("successor_overlaps_unknown_tail".to_owned());
                break;
            }
        }
        if refusal.is_none()
            && pending.held.first().is_some_and(|first| {
                first.record.raw_transport().identity().session()
                    != prepared.record.raw_transport().identity().session()
            })
        {
            refusal = Some("successor_session_changed".to_owned());
        }
        if refusal.is_none()
            && let Some(channel) = channel
            && pending.first_packets[channel].is_none()
        {
            let tail = handoff.tails[channel]
                .as_ref()
                .context("planned handoff tail")?;
            match VerifiedCaptureHandoff::between(&tail.record, &prepared.record) {
                Ok(_) => pending.first_packets[channel] = Some(pending.held.len()),
                Err(error) => refusal = Some(error.to_string()),
            }
        }
        pending.held.push(prepared);
        if let Some(reason) = refusal {
            return self.resolve_grant_handoff(Some(&reason));
        }
        if pending.first_packets.iter().all(Option::is_some) {
            // Proof construction and verification use the real clock. Do not
            // release a full set that became ready after the admission deadline.
            let ready = self.clock.now()?;
            if ready.monotonic.nanos() >= pending.deadline_nanos {
                return self.resolve_grant_handoff(Some("successor_evidence_deadline"));
            }
            pending.evidence_ready_at = Some(ready);
            self.resolve_grant_handoff(None)?;
        }
        Ok(())
    }

    fn resolve_grant_handoff(&mut self, refusal: Option<&str>) -> Result<()> {
        let Some(handoff) = &mut self.grant_handoff else {
            return Ok(());
        };
        let Some(mut pending) = handoff.pending.take() else {
            return Ok(());
        };
        let current = self.generation.load(Ordering::Acquire);
        if current != pending.generation {
            self.record_grant_handoff(&pending, Some("generation_interrupted"), &[])?;
            for prepared in &pending.held {
                self.withhold_stale_delivery(&prepared.delivery, "pending_grant_handoff");
            }
            return self.reset_if_needed();
        }
        let mut proved = Vec::new();
        if refusal.is_none() {
            for (channel, position) in pending.first_packets.iter().enumerate() {
                let position = position.context("missing successor handoff channel")?;
                let tail = handoff.tails[channel]
                    .as_ref()
                    .context("missing prior handoff channel")?;
                let record = Arc::make_mut(&mut pending.held[position].record);
                let proof = record.verify_capture_handoff(&tail.record)?;
                proved.push(json!({"source": handoff.sources[channel], "proof": proof}));
            }
        }
        if !self.record_grant_handoff(&pending, refusal, &proved)? {
            return Ok(());
        }
        if refusal.is_some() {
            self.reset_if_needed()?;
        } else {
            self.observed_generation = pending.generation;
            if self.generation.load(Ordering::Acquire) != pending.generation {
                self.reset_if_needed()?;
                for packet in &pending.held {
                    self.withhold_stale_delivery(&packet.delivery, "grant_handoff_publication");
                }
                return Ok(());
            }
            if let Some(lane) = &mut self.vertical_counts
                && !lane.can_carry_handoff_state()
            {
                let reset = lane.reset(false);
                self.journal.emit(json!({
                    "record_type": "qualified_vertical_count_handoff_reset",
                    "network": self.key.network(), "station": self.key.station(),
                    "connection": self.selected, "generation": self.observed_generation,
                    "qualified_vertical_counts": reset,
                }));
            }
        }
        // Both outcomes resume these current-generation originals in receipt order.
        // An independent transport fault still fences them during processing.
        for packet in pending.held {
            self.process_delivery(packet, true)?;
        }
        Ok(())
    }

    fn record_grant_handoff(
        &self,
        pending: &Pending,
        refusal: Option<&str>,
        proved: &[serde_json::Value],
    ) -> Result<bool> {
        let observed_at = self.clock.now()?;
        Ok(self.journal.try_emit(json!({
            "record_type": "station_grant_handoff",
            "network": self.key.network(), "station": self.key.station(),
            "connection": self.selected,
            "previous_grant": pending.cut.previous, "successor_grant": pending.cut.next,
            "prior_generation": self.observed_generation, "successor_generation": pending.generation,
            "observed_at": observed_at, "boundary_at": pending.cut.observed_at,
            "deadline_monotonic_nanos": pending.deadline_nanos,
            "evidence_ready_at": pending.evidence_ready_at,
            "retained_packets": pending.held.len(), "refusal": refusal, "proved_channels": proved,
            "state": if refusal.is_some() { "scoped_reset" } else { "adjacent_verified" },
        })))
    }
}
