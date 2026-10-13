//! Bounded control-first admission, with one latest unsent viewport per channel.

use super::{QueuedRequest, Request, SharedView, delivery};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};
use tokio::sync::Notify;

const CAPACITY: usize = super::REQUEST_CAPACITY;
const VIEWPORT_CAPACITY: usize = CAPACITY - super::REQUEST_BURST;

#[derive(Default)]
struct State {
    controls: VecDeque<QueuedRequest>,
    viewports: VecDeque<QueuedRequest>,
    control_burst: usize,
    sender_closed: bool,
    receiver_closed: bool,
}

struct Shared {
    state: Mutex<State>,
    ready: Notify,
    closed: Notify,
}

pub(super) struct Sender(Arc<Shared>);
pub(super) struct Receiver(Arc<Shared>, SharedView);

pub(super) fn channel(view: SharedView) -> (Sender, Receiver) {
    let shared = Arc::new(Shared {
        state: Mutex::new(State::default()),
        ready: Notify::new(),
        closed: Notify::new(),
    });
    (Sender(Arc::clone(&shared)), Receiver(shared, view))
}

impl Sender {
    pub(super) fn enqueue(
        &self,
        queued: QueuedRequest,
        view: &SharedView,
    ) -> Result<(), &'static str> {
        let mut state = self
            .0
            .state
            .lock()
            .map_err(|_| "backend admission lock failed")?;
        if state.receiver_closed {
            return Err("the backend connection worker is closed");
        }
        let viewport = matches!(queued.request, Request::Viewport { .. });
        let replaced = if let Request::Viewport {
            canonical_source, ..
        } = &queued.request
        {
            state.viewports.iter().position(|old| matches!(&old.request, Request::Viewport { canonical_source: source, .. } if source == canonical_source))
        } else {
            None
        };
        if replaced.is_none()
            && (state.controls.len() + state.viewports.len() >= CAPACITY
                || viewport && state.viewports.len() >= VIEWPORT_CAPACITY)
        {
            return Err("the bounded backend request queue is full; intent remains unqueued");
        }
        // Record admission before releasing the queue lock, so a worker cannot
        // publish Sent first and then have it overwritten by Queued.
        let mut guard = view
            .lock()
            .map_err(|_| "backend view lock failed during admission")?;
        let view = Arc::make_mut(&mut guard);
        if let Some(index) = replaced
            && let Some(old) = state.viewports.remove(index)
        {
            delivery::record(view, old.id, delivery::Phase::Superseded);
        }
        delivery::record(view, queued.id, delivery::Phase::Queued);
        if viewport {
            state.viewports.push_back(queued);
        } else {
            state.controls.push_back(queued);
        }
        drop(guard);
        drop(state);
        self.0.ready.notify_one();
        Ok(())
    }
}

impl Receiver {
    pub(super) fn is_closed(&self) -> bool {
        self.0
            .state
            .lock()
            .map_or(true, |state| state.sender_closed)
    }

    pub(super) fn try_recv(&self) -> Result<Option<QueuedRequest>, String> {
        let mut state = self
            .0
            .state
            .lock()
            .map_err(|_| "backend admission lock failed".to_owned())?;
        let queued = if !state.viewports.is_empty()
            && (state.controls.is_empty() || state.control_burst >= super::REQUEST_BURST - 1)
        {
            state.control_burst = 0;
            state.viewports.pop_front()
        } else {
            let queued = state.controls.pop_front();
            state.control_burst = if queued.is_some() {
                state.control_burst.saturating_add(1)
            } else {
                0
            };
            queued
        };
        if let Some(queued) = queued {
            return Ok(Some(queued));
        }
        if state.sender_closed {
            return Err("the console closed the request queue".to_owned());
        }
        Ok(None)
    }

    pub(super) async fn recv(&self) -> Option<QueuedRequest> {
        loop {
            let notified = self.0.ready.notified();
            match self.try_recv() {
                Ok(Some(queued)) => return Some(queued),
                Err(_) => return None,
                Ok(None) => {}
            }
            notified.await;
        }
    }

    pub(super) async fn closed(&self) {
        loop {
            let notified = self.0.closed.notified();
            if self.is_closed() {
                return;
            }
            notified.await;
        }
    }
}

impl Drop for Sender {
    fn drop(&mut self) {
        if let Ok(mut state) = self.0.state.lock() {
            state.sender_closed = true;
        }
        self.0.ready.notify_one();
        self.0.closed.notify_one();
    }
}
impl Drop for Receiver {
    fn drop(&mut self) {
        if let Ok(mut state) = self.0.state.lock() {
            state.receiver_closed = true;
            if let Ok(mut guard) = self.1.lock() {
                let view = Arc::make_mut(&mut guard);
                while let Some(queued) = state
                    .controls
                    .pop_front()
                    .or_else(|| state.viewports.pop_front())
                {
                    delivery::record(view, queued.id, delivery::Phase::Failed);
                }
                view.last_command_error = Some(
                    "The connection worker closed before queued requests were sent.".to_owned(),
                );
            }
        }
    }
}
