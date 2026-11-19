//! Observed-policy admission preserves the grid journal and accounts for lost
//! evaluation opportunities when its independent worker cannot keep up.

use anyhow::{Context, Result, ensure};
use eew_core::{Clock, ClockReading};
use eew_protocol::ProductEnvelope;
use std::{
    collections::VecDeque,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicU8, Ordering},
    },
    time::Duration,
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use super::{AuthorityClock, UPSTREAM_PENDING, derived};
use crate::regional_policy_publication::GridInputGap;

pub(super) struct Batch {
    ordinal: u64,
    pub(super) parents: Vec<ProductEnvelope>,
    pub(super) offered_at: ClockReading,
    _bytes: OwnedSemaphorePermit,
}

pub(super) enum Work {
    Grid(Batch),
    Gap(GridInputGap),
    Idle,
    End,
}

#[derive(Clone, Copy, Default)]
pub(super) struct Counts {
    pub(super) accepted: u64,
    pub(super) refused: u64,
    pub(super) discarded_accepted: u64,
}

#[derive(Default)]
struct Queue {
    batches: VecDeque<Batch>,
    gap: Option<GridInputGap>,
    ordinal: u64,
    counts: Counts,
}

impl Queue {
    fn overflow(&mut self, ordinal: u64) -> Result<()> {
        let first = self.batches.front().map_or(ordinal, |grid| grid.ordinal);
        let omitted = ordinal - first + 1;
        if let Some(gap) = &mut self.gap {
            ensure!(
                gap.end()? == first,
                "observed-policy grid gap is not contiguous"
            );
            gap.omitted_grids += omitted;
        } else {
            self.gap = Some(GridInputGap {
                first_grid: first,
                omitted_grids: omitted,
            });
        }
        self.counts.refused += 1;
        self.counts.discarded_accepted += u64::try_from(self.batches.len())?;
        self.batches.clear();
        Ok(())
    }
}

pub(in crate::development_regional) struct Inbox {
    queue: Mutex<Queue>,
    ready: Condvar,
    budget: Arc<Semaphore>,
    pub(super) status: Arc<derived::Status>,
    clock: Arc<AuthorityClock>,
}

impl Inbox {
    pub(super) fn new(clock: Arc<AuthorityClock>) -> Self {
        Self {
            queue: Mutex::default(),
            ready: Condvar::new(),
            budget: Arc::new(Semaphore::new(derived::INPUT_BYTES)),
            status: Arc::default(),
            clock,
        }
    }

    pub(in crate::development_regional) fn offer(&self, parents: Vec<ProductEnvelope>) {
        if let Err(error) = self.enqueue(parents) {
            self.status.fail(error.to_string());
        }
        self.ready.notify_one();
    }

    fn enqueue(&self, parents: Vec<ProductEnvelope>) -> Result<()> {
        let input = if self.status.failure().is_none() {
            Some((
                self.clock.now()?,
                u32::try_from(derived::product_bytes(&parents)?)?,
            ))
        } else {
            None
        };
        let mut queue = self
            .queue
            .lock()
            .map_err(|_| anyhow::anyhow!("observed-policy grid queue poisoned"))?;
        let Some((offered_at, size)) = input.filter(|_| self.status.failure().is_none()) else {
            queue.counts.refused += 1;
            return Ok(());
        };
        queue.ordinal = queue
            .ordinal
            .checked_add(1)
            .context("observed-policy grid ordinal overflow")?;
        let ordinal = queue.ordinal;
        if queue.batches.len() < derived::TASKS
            && let Ok(bytes) = self.budget.clone().try_acquire_many_owned(size)
        {
            queue.batches.push_back(Batch {
                ordinal,
                parents,
                offered_at,
                _bytes: bytes,
            });
            queue.counts.accepted += 1;
        } else {
            // All retained pending work belongs to the prefix we can no
            // longer evaluate completely. A later offer can start a new suffix.
            queue.overflow(ordinal)?;
        }
        Ok(())
    }

    pub(super) fn receive(&self, terminal: &AtomicU8) -> Result<Work> {
        let queue = self
            .queue
            .lock()
            .map_err(|_| anyhow::anyhow!("observed-policy grid queue poisoned"))?;
        let (mut queue, _) = self
            .ready
            .wait_timeout_while(queue, Duration::from_millis(10), |queue| {
                queue.gap.is_none()
                    && queue.batches.is_empty()
                    && terminal.load(Ordering::Acquire) == UPSTREAM_PENDING
                    && self.status.failure().is_none()
            })
            .map_err(|_| anyhow::anyhow!("observed-policy grid queue poisoned"))?;
        Ok(if let Some(gap) = queue.gap.take() {
            Work::Gap(gap)
        } else if let Some(batch) = queue.batches.pop_front() {
            Work::Grid(batch)
        } else if terminal.load(Ordering::Acquire) != UPSTREAM_PENDING {
            Work::End
        } else {
            Work::Idle
        })
    }

    pub(super) fn wake(&self) {
        self.ready.notify_one();
    }

    pub(super) fn counts(&self) -> Counts {
        self.queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .counts
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::development_regional::Authority;
    use eew_core::ManualClock;
    use eew_domain::{MonotonicTimestamp, ServerReceiptTimestamp, UtcTimestamp};
    use tokio::sync::watch;

    #[test]
    fn stalled_consumer_discards_an_exact_pending_range_and_accepts_a_fresh_grid() -> Result<()> {
        let utc = UtcTimestamp::from_unix_nanos(0)?;
        let clock = Arc::new(AuthorityClock {
            inner: Arc::new(ManualClock::new(
                ServerReceiptTimestamp::new(utc),
                MonotonicTimestamp::from_nanos(0),
            )),
            last: Mutex::default(),
            authority: Arc::new(Authority {
                failure: Mutex::default(),
                leases: Mutex::default(),
                stop: watch::channel(false).0,
            }),
        });
        let inbox = Inbox::new(clock);
        let terminal = AtomicU8::new(UPSTREAM_PENDING);
        inbox.offer(Vec::new());
        let Work::Grid(first) = inbox.receive(&terminal)? else {
            anyhow::bail!("missing first grid")
        };
        assert_eq!(first.ordinal, 1);

        // An in-flight grid remains individually accountable while the queue
        // overflows twice and all work before the next input is invalidated.
        for _ in 0..(2 * (derived::TASKS + 1)) {
            inbox.offer(Vec::new());
        }
        inbox.offer(Vec::new());

        let Work::Gap(gap) = inbox.receive(&terminal)? else {
            anyhow::bail!("missing grid omission interval")
        };
        assert_eq!(gap.first_grid, 2);
        assert_eq!(gap.omitted_grids, u64::try_from(2 * (derived::TASKS + 1))?);
        let Work::Grid(fresh) = inbox.receive(&terminal)? else {
            anyhow::bail!("fresh grid was unavailable after recorded omission")
        };
        assert_eq!(fresh.ordinal, gap.end()?);
        let counts = inbox.counts();
        assert_eq!(counts.accepted, u64::try_from(2 * (derived::TASKS + 1))?);
        assert_eq!(
            counts.discarded_accepted,
            u64::try_from(2 * derived::TASKS)?
        );
        assert_eq!(counts.refused, 2);
        assert!(inbox.status.failure().is_none());
        terminal.store(1, Ordering::Release);
        assert!(matches!(inbox.receive(&terminal)?, Work::End));
        Ok(())
    }
}
