use std::io;

use tokio::runtime::{Builder, Runtime};

/// Fixed async executor worker count for the R0 single-host deployment profile.
pub const GROUNDWORK_ASYNC_WORKER_THREADS: usize = 2;

/// Builds the explicit R0 async runtime.
///
/// Filesystem capture and hashing still run through the blocking pool; the
/// pipeline serially awaits one such job at a time. This runtime is not a future
/// scientific CPU worker pool.
pub fn build_groundwork_runtime() -> io::Result<Runtime> {
    Builder::new_multi_thread()
        .worker_threads(GROUNDWORK_ASYNC_WORKER_THREADS)
        .thread_name("eew-groundwork")
        .enable_all()
        .build()
}

#[cfg(test)]
mod tests {
    use super::{GROUNDWORK_ASYNC_WORKER_THREADS, build_groundwork_runtime};

    #[test]
    fn groundwork_runtime_has_fixed_worker_count() -> Result<(), Box<dyn std::error::Error>> {
        let runtime = build_groundwork_runtime()?;
        assert_eq!(
            runtime.metrics().num_workers(),
            GROUNDWORK_ASYNC_WORKER_THREADS
        );
        Ok(())
    }
}
