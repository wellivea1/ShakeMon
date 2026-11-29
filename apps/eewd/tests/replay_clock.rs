//! Actual local daemon playback with no rendering client or frame-sized steps.

#[path = "common/rpv_archived_motion.rs"]
mod rpv_archived_motion;

use eew_backend::{DEFAULT_MAX_FRAME_BYTES, client_hello, read_frame, write_frame};
use eew_protocol::{
    BuildIdentity, COMMAND_SCHEMA, Command, CommandArguments, CommandStatus, CommandType,
    LogicalMessage, OpaqueId, PROTOCOL_VERSION, ProtocolTimestamp, Snapshot,
};
use std::{
    error::Error,
    process::{Child, Stdio},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::io::AsyncWriteExt;

#[cfg(windows)]
type Stream = tokio::net::windows::named_pipe::NamedPipeClient;
#[cfg(not(windows))]
type Stream = tokio::net::UnixStream;

struct Daemon(Child);
impl Drop for Daemon {
    fn drop(&mut self) {
        let _kill = self.0.kill();
        let _wait = self.0.wait();
    }
}

async fn connect(endpoint: &str) -> Result<Stream, Box<dyn Error>> {
    Ok(tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            #[cfg(windows)]
            let connected = tokio::net::windows::named_pipe::ClientOptions::new().open(endpoint);
            #[cfg(not(windows))]
            let connected = tokio::net::UnixStream::connect(endpoint).await;
            if let Ok(stream) = connected {
                return stream;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await?)
}

async fn snapshot(stream: &mut Stream) -> Result<(Snapshot, OpaqueId), Box<dyn Error>> {
    let hello = client_hello(
        "console.replay-clock",
        BuildIdentity {
            build_id: OpaqueId::new("build", "replay-clock-test")?,
            commit_sha: "0".repeat(40),
            version: "test".to_owned(),
            target: "test".to_owned(),
            dirty: false,
        },
        ProtocolTimestamp::parse("2026-10-12T00:00:00Z")?,
        u64::from(DEFAULT_MAX_FRAME_BYTES),
    )?;
    let client_id = hello.client_instance_id.clone();
    write_frame(
        stream,
        &LogicalMessage::ClientHello(Box::new(hello)),
        DEFAULT_MAX_FRAME_BYTES,
    )
    .await?;
    assert!(matches!(
        read_frame(stream, DEFAULT_MAX_FRAME_BYTES).await?,
        LogicalMessage::ServerHello(_)
    ));
    let LogicalMessage::Snapshot(snapshot) = read_frame(stream, DEFAULT_MAX_FRAME_BYTES).await?
    else {
        return Err("initial snapshot missing".into());
    };
    Ok((*snapshot, client_id))
}

#[tokio::test]
async fn replay_continues_without_a_console_and_ticks_through_a_partial_client_frame()
-> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let nonce = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    #[cfg(windows)]
    let endpoint = format!(r"\\.\pipe\eew-replay-clock-{}-{nonce}", std::process::id());
    #[cfg(not(windows))]
    let endpoint = temp
        .path()
        .join("ipc")
        .join(format!("replay-{nonce}.sock"))
        .to_string_lossy()
        .into_owned();
    // An explicitly supplied retained binary permits an executed before/fix
    // reproduction using this same public protocol test.
    let binary = std::env::var_os("EEW_REPLAY_CLOCK_DAEMON")
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_eewd").into());
    let mut process = std::process::Command::new(binary);
    process
        .args(["--serve", "--endpoint", &endpoint])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(temp.path().join("daemon.stderr"))?);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        process.creation_flags(0x0800_0000);
    }
    let _daemon = Daemon(process.spawn()?);
    tokio::time::timeout(Duration::from_secs(15), async {
        let mut stream = connect(&endpoint).await?;
        let (initial, client_id) = snapshot(&mut stream).await?;
        let play = Command {
            schema_version: COMMAND_SCHEMA.to_owned(),
            protocol_version: PROTOCOL_VERSION.to_owned(),
            message_id: OpaqueId::new("message", "play")?,
            command_id: OpaqueId::new("command", "play")?,
            generated_utc: ProtocolTimestamp::parse("2026-10-12T00:00:00Z")?,
            client_instance_id: client_id,
            expected_service_instance_id: initial.service_instance_id,
            expected_stream_epoch: initial.stream_epoch,
            command_type: CommandType::Play,
            arguments: CommandArguments::default(),
        };
        write_frame(
            &mut stream,
            &LogicalMessage::Command(Box::new(play.clone())),
            DEFAULT_MAX_FRAME_BYTES,
        )
        .await?;
        loop {
            if let LogicalMessage::CommandResult(result) =
                read_frame(&mut stream, DEFAULT_MAX_FRAME_BYTES).await?
                && result.command_id == play.command_id
            {
                assert_eq!(result.status, CommandStatus::Completed);
                break;
            }
        }
        drop(stream);
        tokio::time::sleep(Duration::from_millis(650)).await;
        let mut stream = connect(&endpoint).await?;
        let (reconnected, _) = snapshot(&mut stream).await?;
        let position = reconnected
            .clock
            .replay_position_ns
            .ok_or("replay cursor")?;
        assert!(
            position >= 500_000_000,
            "playback stopped when the console closed: {position}"
        );
        // The owner keeps a partially read header alive while servicing ticks.
        stream.write_all(&[0, 0]).await?;
        loop {
            if let LogicalMessage::Delta(delta) =
                read_frame(&mut stream, DEFAULT_MAX_FRAME_BYTES).await?
                && delta
                    .clock
                    .replay_position_ns
                    .is_some_and(|at| at > position)
            {
                break;
            }
        }
        Ok::<(), Box<dyn Error>>(())
    })
    .await??;
    Ok(())
}
