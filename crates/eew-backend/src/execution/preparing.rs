//! One blocking historical/replay worker and one latest queued replacement.

use super::{Arc, BackendService, Command};
use crate::{
    CommandOutcome,
    preparation::Cancellation,
    service::{PreparedReplay, ReplayWork},
};
use eew_protocol::ProducerIdentity;
use std::path::{Path, PathBuf};

pub(super) type Prepare = dyn Fn(&ProducerIdentity, &Path, bool, &dyn Fn() -> bool) -> Result<PreparedReplay, String>
    + Send
    + Sync;

pub(super) type Advance =
    dyn Fn(ReplayWork, u64, &dyn Fn() -> bool) -> Result<ReplayWork, String> + Send + Sync;

enum Intent {
    Open {
        producer: ProducerIdentity,
        path: PathBuf,
    },
    Advance {
        target: u64,
    },
}

pub(super) enum Finished {
    Open(Box<PreparedReplay>),
    Advance(Box<ReplayWork>),
}

struct Pending {
    generation: u64,
    command: Box<Command>,
    intent: Intent,
}

struct Running {
    request: Option<Pending>,
    cancel: Cancellation,
    worker: tokio::task::JoinHandle<Result<Finished, String>>,
}

pub(super) struct Reply {
    pub(super) generation: u64,
    pub(super) outcome: CommandOutcome,
}

pub(super) struct Preparations {
    prepare: Arc<Prepare>,
    advance: Arc<Advance>,
    running: Option<Running>,
    queued: Option<Pending>,
}

impl Preparations {
    #[cfg(test)]
    pub(super) fn new(prepare: Arc<Prepare>) -> Self {
        Self::with_advance(prepare, Arc::new(ReplayWork::advance))
    }

    pub(super) fn with_advance(prepare: Arc<Prepare>, advance: Arc<Advance>) -> Self {
        Self {
            prepare,
            advance,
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
        let intent = if command.command_type == eew_protocol::CommandType::OpenVerifiedReplay {
            service
                .admit_preparation(&command)
                .map(|(producer, path)| Intent::Open { producer, path })
        } else {
            service
                .admit_replay_work(&command)
                .map(|target| Intent::Advance { target })
        };
        let intent = match intent {
            Ok(input) => input,
            Err(outcome) => {
                return vec![Reply {
                    generation,
                    outcome: *outcome,
                }];
            }
        };
        if matches!(intent, Intent::Advance { .. })
            && [
                self.running.as_ref().and_then(|r| r.request.as_ref()),
                self.queued.as_ref(),
            ]
            .into_iter()
            .flatten()
            .any(|pending| matches!(pending.intent, Intent::Open { .. }))
        {
            return vec![Reply {
                generation,
                outcome: service.reject_pending_replay_open(&command),
            }];
        }
        let mut replies = self.cancel(service);
        let advancing = matches!(intent, Intent::Advance { .. });
        self.queued = Some(Pending {
            generation,
            command,
            intent,
        });
        if advancing {
            service.set_replay_work_pending(true);
        }
        replies.extend(self.start(service));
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

    pub(super) fn cancel_pinned_open(&mut self, service: &mut BackendService) {
        // Enqueuing a replacement already retires any running intent.
        let pending = self
            .queued
            .as_ref()
            .or_else(|| self.running.as_ref()?.request.as_ref());
        if pending.is_some_and(|request| {
            request
                .command
                .arguments
                .expected_descriptor_sha256
                .is_some()
        }) {
            // The predecessor connection is gone. Keep the superseded receipt
            // for an exact retry and remove the worker's adoption slot.
            drop(self.cancel(service));
        }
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

    fn start(&mut self, service: &mut BackendService) -> Vec<Reply> {
        if self.running.is_some() {
            return Vec::new();
        }
        let Some(request) = self.queued.take() else {
            return Vec::new();
        };
        if let Some(outcome) = service.preflight_command(&request.command) {
            service.set_replay_work_pending(false);
            return vec![Reply {
                generation: request.generation,
                outcome,
            }];
        }
        let cancel = Cancellation::default();
        let stopping = cancel.clone();
        let prepare = self.prepare.clone();
        let worker = match &request.intent {
            Intent::Open { producer, path } => {
                let producer = producer.clone();
                let path = path.clone();
                let include_digest = request
                    .command
                    .arguments
                    .expected_descriptor_sha256
                    .is_some();
                tokio::task::spawn_blocking(move || {
                    prepare(&producer, &path, include_digest, &|| stopping.cancelled())
                        .map(|p| Finished::Open(Box::new(p)))
                })
            }
            Intent::Advance { target } => {
                let work = match service.begin_replay_work() {
                    Ok(work) => work,
                    Err(error) => {
                        service.set_replay_work_pending(false);
                        return vec![Reply {
                            generation: request.generation,
                            outcome: service
                                .finish_replay_work(&request.command, Err(error.to_string())),
                        }];
                    }
                };
                service.set_replay_work_pending(true);
                let target = *target;
                let advance = self.advance.clone();
                tokio::task::spawn_blocking(move || {
                    advance(work, target, &|| stopping.cancelled())
                        .map(|p| Finished::Advance(Box::new(p)))
                })
            }
        };
        self.running = Some(Running {
            request: Some(request),
            cancel,
            worker,
        });
        Vec::new()
    }

    pub(super) async fn wait(&mut self) -> Result<Finished, String> {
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
        prepared: Result<Finished, String>,
    ) -> Vec<Reply> {
        let mut replies = Vec::with_capacity(1);
        service.set_replay_work_pending(false);
        if let Some(running) = self.running.take()
            && let Some(request) = running.request
        {
            replies.push(Reply {
                generation: request.generation,
                outcome: match request.intent {
                    Intent::Open { .. } => service.finish_preparation(
                        &request.command,
                        prepared.and_then(|p| match p {
                            Finished::Open(p) => Ok(*p),
                            Finished::Advance(_) => {
                                Err("unexpected replay worker result".to_owned())
                            }
                        }),
                    ),
                    Intent::Advance { .. } => service.finish_replay_work(
                        &request.command,
                        prepared.and_then(|p| match p {
                            Finished::Advance(p) => Ok(*p),
                            Finished::Open(_) => {
                                Err("unexpected preparation worker result".to_owned())
                            }
                        }),
                    ),
                },
            });
        }
        // A cancelled worker must actually return before its replacement starts.
        replies.extend(self.start(service));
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
