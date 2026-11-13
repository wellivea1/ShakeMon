//! Local request transport states; backend acknowledgements retain their status.

use super::{BackendView, CommandStatus};

const RECENT_TERMINAL: usize = 64;
pub(super) const MAX_IN_FLIGHT: usize = 16;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Phase {
    Queued,
    Sent,
    Acknowledged(CommandStatus),
    Superseded,
    Failed,
}

impl Phase {
    fn active(&self) -> bool {
        matches!(self, Self::Queued | Self::Sent)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Delivery {
    pub id: u64,
    pub phase: Phase,
}

pub(super) fn record(view: &mut BackendView, id: u64, phase: Phase) {
    if let Some(old) = view.deliveries.iter_mut().find(|old| old.id == id) {
        old.phase = phase;
    } else {
        view.deliveries.push_back(Delivery { id, phase });
    }
    while view.deliveries.iter().filter(|d| !d.phase.active()).count() > RECENT_TERMINAL {
        if let Some(index) = view.deliveries.iter().position(|d| !d.phase.active()) {
            view.deliveries.remove(index);
        }
    }
}

impl BackendView {
    pub(crate) fn delivery(&self, id: &super::OpaqueId) -> Option<&Phase> {
        let numeric = id
            .as_str()
            .strip_prefix("command.console.")?
            .rsplit('.')
            .next()?
            .parse::<u64>()
            .ok()?;
        self.deliveries
            .iter()
            .find(|d| d.id == numeric)
            .map(|d| &d.phase)
    }
}
