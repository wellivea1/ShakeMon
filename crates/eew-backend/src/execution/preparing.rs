//! At most one blocking preparation and one latest queued replacement.

use super::{Arc, BackendService, Command};
use crate::{CommandOutcome, preparation::Cancellation, service::PreparedReplay};
use eew_protocol::ProducerIdentity;
use std::path::{Path, PathBuf};

pub(super) type Prepare = dyn Fn(&ProducerIdentity, &Path, &dyn Fn() -> bool) -> Result<PreparedReplay, String>
    + Send
    + Sync;

struct Pending {
    generation: u64,
    command: Box<Command>,
    producer: ProducerIdentity,
    path: PathBuf,
}

struct Running {
    request: Option<Pending>,
    cancel: Cancellation,
    worker: tokio::task::JoinHandle<Result<PreparedReplay, String>>,
}

pub(super) struct Reply {
    pub(super) generation: u64,
    pub(super) outcome: CommandOutcome,
}

pub(super) struct Preparations {
    prepare: Arc<Prepare>,
    running: Option<Running>,
    queued: Option<Pending>,
}

impl Preparations {
    pub(super) fn new(prepare: Arc<Prepare>) -> Self {
        Self {
            prepare,
            running: None,
            queued: None,
        }
    }

    pub(super) fn has_worker(&self) -> bool {
        self.running.is_some()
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
        let (producer, path) = match service.admit_preparation(&command) {
            Ok(input) => input,
            Err(outcome) => {
                return vec![Reply {
                    generation,
                    outcome: *outcome,
                }];
            }
        };
        let replies = self.cancel(service);
        self.queued = Some(Pending {
            generation,
            command,
            producer,
            path,
        });
        self.start();
        replies
    }

    pub(super) fn pending_reply(
        &mut self,
        service: &mut BackendService,
        generation: u64,
        command: &Command,
    ) -> Option<Vec<Reply>> {
        for pending in [
            self.running.as_mut().and_then(|r| r.request.as_mut()),
            self.queued.as_mut(),
        ]
        .into_iter()
        .flatten()
        {
            if pending.command.command_id == command.command_id {
                if crate::service::same_command(&pending.command, command) {
                    // A reconnect retry takes over delivery of the one terminal receipt.
                    pending.generation = generation;
                    return Some(Vec::new());
                }
                return Some(vec![Reply {
                    generation,
                    outcome: service.preparation_identity_conflict(command),
                }]);
            }
        }
        None
    }

    pub(super) fn cancel(&mut self, service: &mut BackendService) -> Vec<Reply> {
        let mut replies = Vec::with_capacity(2);
        if let Some(running) = self.running.as_mut() {
            running.cancel.cancel();
            if let Some(request) = running.request.take() {
                replies.push(Reply {
                    generation: request.generation,
                    outcome: service.supersede_preparation(&request.command),
                });
            }
        }
        if let Some(request) = self.queued.take() {
            replies.push(Reply {
                generation: request.generation,
                outcome: service.supersede_preparation(&request.command),
            });
        }
        replies
    }

    fn start(&mut self) {
        if self.running.is_some() {
            return;
        }
        let Some(request) = self.queued.take() else {
            return;
        };
        let cancel = Cancellation::default();
        let stopping = cancel.clone();
        let prepare = self.prepare.clone();
        let producer = request.producer.clone();
        let path = request.path.clone();
        let worker = tokio::task::spawn_blocking(move || {
            prepare(&producer, &path, &|| stopping.cancelled())
        });
        self.running = Some(Running {
            request: Some(request),
            cancel,
            worker,
        });
    }

    pub(super) async fn wait(&mut self) -> Result<PreparedReplay, String> {
        let Some(running) = &mut self.running else {
            return std::future::pending().await;
        };
        (&mut running.worker)
            .await
            .map_err(|error| format!("historical preparation worker failed: {error}"))?
    }

    pub(super) fn finish(
        &mut self,
        service: &mut BackendService,
        prepared: Result<PreparedReplay, String>,
    ) -> Vec<Reply> {
        let mut replies = Vec::with_capacity(1);
        if let Some(running) = self.running.take()
            && let Some(request) = running.request
        {
            replies.push(Reply {
                generation: request.generation,
                outcome: service.finish_preparation(&request.command, prepared),
            });
        }
        // A cancelled worker must actually return before its replacement starts.
        self.start();
        replies
    }
}

impl Drop for Preparations {
    fn drop(&mut self) {
        if let Some(running) = &self.running {
            running.cancel.cancel();
        }
    }
}
