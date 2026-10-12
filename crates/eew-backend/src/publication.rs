//! A small writer-admission clock gate, separate from scientific ownership.

use std::sync::{Arc, Mutex};

use eew_core::Clock;
use eew_domain::MonotonicTimestamp;
use eew_protocol::{BackendPublication, ProtocolTimestamp};

use crate::BackendError;

pub(crate) struct PublicationGate {
    clock: Arc<dyn Clock>,
    last: Mutex<Option<MonotonicTimestamp>>,
}

impl PublicationGate {
    pub(crate) fn new(clock: Arc<dyn Clock>) -> Self {
        Self {
            clock,
            last: Mutex::new(None),
        }
    }

    pub(crate) fn begin(&self) -> Result<BackendPublication, BackendError> {
        // Serialize only clock admission, never encoding, signing, disk or IO.
        let mut last = self
            .last
            .lock()
            .map_err(|_| BackendError::PublicationGateUnavailable)?;
        let reading = self.clock.now()?;
        if let Some(previous) = *last
            && reading.monotonic < previous
        {
            return Err(BackendError::PublicationClockMovedBackwards {
                previous_nanos: previous.nanos(),
                observed_nanos: reading.monotonic.nanos(),
            });
        }
        let publication = BackendPublication::host_unqualified(
            ProtocolTimestamp::from_utc(reading.utc.utc()),
            reading.monotonic,
        );
        publication.validate()?;
        *last = Some(reading.monotonic);
        Ok(publication)
    }
}
