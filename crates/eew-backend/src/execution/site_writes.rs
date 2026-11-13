//! One admitted durable site write, independent of replay and connection IO.

use super::{Arc, BackendService, Command, Reply};
use crate::service::{PendingSiteChange, WrittenSiteChange};

pub(super) type Write = dyn Fn(PendingSiteChange) -> WrittenSiteChange + Send + Sync;
const WRITE_DEADLINE: std::time::Duration = std::time::Duration::from_secs(5);

struct Running {
    generation: u64,
    command: Box<Command>,
    worker: tokio::task::JoinHandle<WrittenSiteChange>,
    deadline: Option<tokio::time::Instant>,
    terminal: Option<eew_protocol::CommandResult>,
}

pub(super) struct SiteWrites {
    write: Arc<Write>,
    running: Option<Running>,
}

impl SiteWrites {
    pub(super) fn new(write: Arc<Write>) -> Self {
        Self {
            write,
            running: None,
        }
    }

    pub(super) fn has_worker(&self) -> bool {
        self.running.is_some()
    }

    pub(super) fn deadline(&self) -> Option<tokio::time::Instant> {
        self.running.as_ref().and_then(|running| running.deadline)
    }

    /// Handle retries of the pending identity before normal command dispatch,
    /// including a conflicting use of that identity for another command type.
    pub(super) fn pending_reply(
        &mut self,
        service: &mut BackendService,
        generation: u64,
        command: &Command,
    ) -> Option<Vec<Reply>> {
        let running = self.running.as_mut()?;
        if running.command.command_id != command.command_id {
            return None;
        }
        if !crate::service::same_command(&running.command, command) {
            return Some(vec![Reply {
                generation,
                outcome: service.preparation_identity_conflict(command),
            }]);
        }
        running.generation = generation;
        if let Some(result) = &running.terminal {
            return Some(vec![Reply {
                generation,
                outcome: service.retry_terminal_site_write(command, result),
            }]);
        }
        Some(Vec::new())
    }

    pub(super) fn admit(
        &mut self,
        service: &mut BackendService,
        generation: u64,
        command: Box<Command>,
    ) -> Vec<Reply> {
        if let Some(replies) = self.pending_reply(service, generation, &command) {
            return replies;
        }
        if self.running.is_some() {
            return vec![Reply {
                generation,
                outcome: service.reject_busy_site_write(&command),
            }];
        }
        let change = match service.admit_site_write(&command) {
            Ok(change) => change,
            Err(outcome) => {
                return vec![Reply {
                    generation,
                    outcome: *outcome,
                }];
            }
        };
        let write = self.write.clone();
        let deadline = tokio::time::Instant::now() + WRITE_DEADLINE;
        let worker = tokio::task::spawn_blocking(move || write(change));
        self.running = Some(Running {
            generation,
            command,
            worker,
            deadline: Some(deadline),
            terminal: None,
        });
        Vec::new()
    }

    pub(super) async fn wait(&mut self) -> Result<WrittenSiteChange, String> {
        let Some(running) = &mut self.running else {
            return std::future::pending().await;
        };
        (&mut running.worker)
            .await
            .map_err(|error| format!("site writer failed: {error}"))
    }

    pub(super) fn timeout(&mut self, service: &mut BackendService) -> Vec<Reply> {
        let Some(running) = &mut self.running else {
            return Vec::new();
        };
        if running.deadline.take().is_none() {
            return Vec::new();
        }
        // A blocking write cannot be cancelled after admission. Keep its only
        // slot occupied until it actually returns; a late success stays latched.
        let outcome = service.fail_site_write(&running.command,
            "writer acknowledgement deadline exceeded; restart only after the admitted write has drained");
        running.terminal = Some(outcome.result.clone());
        vec![Reply {
            generation: running.generation,
            outcome,
        }]
    }

    pub(super) fn finish(
        &mut self,
        service: &mut BackendService,
        written: Result<WrittenSiteChange, String>,
    ) -> Vec<Reply> {
        // When completion and timer are both ready, select ordering must not
        // admit an acknowledgement observed after its declared deadline.
        let late = self
            .deadline()
            .is_some_and(|deadline| tokio::time::Instant::now() >= deadline);
        let replies = if late {
            self.timeout(service)
        } else {
            Vec::new()
        };
        let Some(running) = self.running.take() else {
            return Vec::new();
        };
        if let Some(result) = running.terminal {
            // The terminal uncertainty receipt has already been recorded. Do
            // not adopt late output or clear a latch by guessing the disk state.
            // Restore its receipt if navigation retired the response window.
            drop(service.retry_terminal_site_write(&running.command, &result));
            return replies;
        }
        let outcome = match written {
            Ok(written) => service.finish_site_write(&running.command, written),
            Err(reason) => service.fail_site_write(&running.command, &reason),
        };
        vec![Reply {
            generation: running.generation,
            outcome,
        }]
    }
}

#[cfg(test)]
mod tests;
