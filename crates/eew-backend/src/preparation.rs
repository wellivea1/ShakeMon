//! Cooperative stop signal for the single owned historical preparation worker.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[derive(Clone, Default)]
pub(crate) struct Cancellation(Arc<AtomicBool>);

impl Cancellation {
    pub(crate) fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }
    pub(crate) fn cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

pub(crate) fn checkpoint(cancelled: &dyn Fn() -> bool) -> Result<(), crate::BackendError> {
    if cancelled() {
        Err(crate::BackendError::PreparationCancelled)
    } else {
        Ok(())
    }
}
