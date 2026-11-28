//! Opt-in local service timing. These clocks never drive replay or products.

use std::{
    sync::OnceLock,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

pub(super) fn mark(stage: &'static str, ordinal: u64) {
    const TARGET: &str = "eewd::recorded_regional::timing";
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    if tracing::enabled!(target: TARGET, tracing::Level::DEBUG) {
        let now = Instant::now();
        let host_utc_nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|elapsed| u64::try_from(elapsed.as_nanos()).ok());
        tracing::debug!(
            target: TARGET,
            recorded_stage = stage,
            ordinal,
            process_elapsed_nanos = u64::try_from(
                now.duration_since(*ORIGIN.get_or_init(|| now)).as_nanos()
            ).unwrap_or(u64::MAX),
            host_utc_nanos,
        );
    }
}
