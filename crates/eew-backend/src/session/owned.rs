//! Transport consumer for the daemon execution owner.

use eew_protocol::{LogicalMessage, PROTOCOL_ERROR_SCHEMA, PROTOCOL_VERSION, TypedError};
use tokio::io::{AsyncRead, AsyncWrite};

use super::{
    DevelopmentSigner, FrameError, HANDSHAKE_TIMEOUT, SessionError, SignedSessionRequest,
    WRITE_TIMEOUT, write_bounded,
};
use crate::execution::{Checkpoint, ExecutionHandle, Failure};

/// Serve a connection without borrowing scientific state across IO. Frame
/// reads live until completion or closure of the entire connection.
///
/// # Errors
/// Returns framing, publication, persistence, owner or explicit output-lag errors.
pub async fn serve_owned<S: AsyncRead + AsyncWrite + Unpin>(
    mut stream: S,
    owner: &ExecutionHandle,
    signer: Option<DevelopmentSigner>,
) -> Result<(), SessionError> {
    let incoming: serde_json::Value = tokio::time::timeout(
        HANDSHAKE_TIMEOUT,
        crate::read_frame(&mut stream, crate::DEFAULT_MAX_FRAME_BYTES),
    )
    .await
    .map_err(|_| SessionError::Timeout {
        operation: "waiting for the client hello",
    })??;
    let (hello, mut signing) = if let Some(signer) = signer {
        let request: SignedSessionRequest =
            serde_json::from_value(incoming).map_err(|error| FrameError::NotJson {
                reason: error.to_string(),
            })?;
        request.validate()?;
        if request.recorded_policy_start.is_some() {
            return Err(eew_protocol::signed::SignedError::UnsupportedMessage.into());
        }
        (request.hello, Some(signer.session(request.session_nonce)))
    } else {
        let message: LogicalMessage =
            serde_json::from_value(incoming).map_err(|error| FrameError::NotJson {
                reason: error.to_string(),
            })?;
        let LogicalMessage::ClientHello(hello) = message else {
            return Err(SessionError::UnexpectedMessage {
                observed: super::message_label(&message),
            });
        };
        (*hello, None)
    };
    hello.validate()?;
    let connection = owner.connect(hello).await?;
    let generation = connection.generation;
    let maximum = connection.maximum;
    let limits = connection.limits;
    let gate = connection.gate;
    let mut output = connection.output;
    let mut failure = connection.failure;
    let (mut reader, mut writer) = tokio::io::split(&mut stream);
    let reading = async {
        loop {
            let message: LogicalMessage = match crate::read_frame(&mut reader, maximum).await {
                Ok(message) => message,
                Err(FrameError::Closed) => return Ok(()),
                Err(error) if error.stream_is_resumable() => {
                    owner.malformed(generation).await?;
                    continue;
                }
                Err(error) => return Err(error.into()),
            };
            if let LogicalMessage::Command(command) = message {
                owner.command(generation, *command).await?;
            } else {
                owner.malformed(generation).await?;
            }
        }
    };
    let writing = async {
        while let Some(mut emission) = output.recv().await {
            let refusal = if emission.checkpoint.is_some() {
                storage_refusal(&emission.messages)?
            } else {
                None
            };
            for message in &mut emission.messages {
                if matches!(
                    message,
                    LogicalMessage::Snapshot(_) | LogicalMessage::Delta(_)
                ) && let Some(checkpoint) = emission.checkpoint.take()
                    && let Err(error) = persist(checkpoint).await
                {
                    if let Some(refusal) = &refusal {
                        drop(write_bounded(&mut writer, refusal, maximum, &mut signing).await);
                    }
                    return Err(error);
                }
                match message {
                    LogicalMessage::Snapshot(snapshot) => {
                        snapshot.validate_publication_draft(limits)?;
                        snapshot.backend_publication = Some(gate.begin()?);
                        snapshot.validate(limits)?;
                    }
                    LogicalMessage::Delta(delta) => {
                        delta.validate_publication_draft(limits)?;
                        delta.backend_publication = Some(gate.begin()?);
                        delta.validate(limits)?;
                    }
                    _ => {}
                }
                write_bounded(&mut writer, message, maximum, &mut signing).await?;
            }
            if emission.finish {
                return Ok(());
            }
        }
        Err(SessionError::ExecutionUnavailable)
    };
    let failed = async {
        loop {
            let observed = failure.borrow_and_update().clone();
            if let Some(observed) = observed {
                return Err(match observed {
                    Failure::Lagged => SessionError::OutputLagged,
                    Failure::Backend(reason) => SessionError::Execution { reason },
                });
            }
            failure
                .changed()
                .await
                .map_err(|_| SessionError::ExecutionUnavailable)?;
        }
    };
    // Only whole-connection closure cancels an incomplete read or write.
    tokio::select! {
        biased;
        result = failed => result,
        result = writing => result,
        result = reading => result,
    }
}

struct CheckpointWait {
    file: std::sync::Arc<crate::reconstruction::ReconstructionFile>,
    acknowledged: bool,
}
impl Drop for CheckpointWait {
    fn drop(&mut self) {
        if !self.acknowledged {
            self.file.latch();
        }
    }
}

async fn persist(checkpoint: Checkpoint) -> Result<(), SessionError> {
    let serial = checkpoint.file.serial_checkpoint().await;
    let job = checkpoint
        .file
        .start(&checkpoint.record)
        .inspect_err(|_| checkpoint.file.latch())?;
    let guard = CheckpointWait {
        file: checkpoint.file,
        acknowledged: false,
    };
    // Dropping the connection must not abandon an already submitted job's
    // acknowledgement. Keep its bounded wait and serialization permit alive;
    // a replacement connection waits without blocking the execution owner.
    tokio::spawn(async move {
        let _serial = serial;
        let mut guard = guard;
        match tokio::time::timeout(WRITE_TIMEOUT, job).await {
            Ok(Ok(result)) => {
                guard.acknowledged = result.is_ok();
                result.map_err(Into::into)
            }
            Ok(Err(_)) => Err(crate::reconstruction::ReconstructionError::WriterUnavailable.into()),
            Err(_) => Err(crate::reconstruction::ReconstructionError::Timeout.into()),
        }
    })
    .await
    .map_err(|_| crate::reconstruction::ReconstructionError::WriterUnavailable)?
}

fn storage_refusal(messages: &[LogicalMessage]) -> Result<Option<LogicalMessage>, SessionError> {
    let cut = messages.iter().find_map(|message| match message {
        LogicalMessage::Snapshot(snapshot) => Some((
            snapshot.generated_utc,
            &snapshot.service_instance_id,
            &snapshot.stream_epoch,
        )),
        LogicalMessage::Delta(delta) => Some((
            delta.generated_utc,
            &delta.service_instance_id,
            &delta.stream_epoch,
        )),
        _ => None,
    });
    let Some((generated_utc, instance, epoch)) = cut else {
        return Ok(None);
    };
    Ok(Some(LogicalMessage::ProtocolError(Box::new(
        eew_protocol::ProtocolErrorMessage {
            schema_version: PROTOCOL_ERROR_SCHEMA.to_owned(),
            protocol_version: PROTOCOL_VERSION.to_owned(),
            message_id: crate::identity("message.replay-storage-failure")?,
            generated_utc,
            service_instance_id: Some(instance.clone()),
            stream_epoch: Some(epoch.clone()),
            expected_sequence: None,
            error: TypedError {
                category: eew_protocol::ErrorCategory::StorageFailure,
                message:
                    "private replay checkpoint could not be acknowledged; state publication paused"
                        .to_owned(),
                recoverability: eew_protocol::Recoverability::Fatal,
                details: None,
            },
        },
    ))))
}
