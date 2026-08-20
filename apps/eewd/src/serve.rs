//! `eewd serve`: the headless backend a console connects to.
//!
//! One authority, one endpoint. ADR-0036 chose a length-prefixed frame over a
//! platform-local pipe — a named pipe on Windows, a Unix-domain socket
//! elsewhere — so nothing is reachable from the network and access is governed
//! by ordinary filesystem permissions rather than by an authentication layer
//! the local contract has not designed.
//!
//! The daemon outlives its clients. A console that closes, crashes, or is
//! killed ends one session; the service keeps its state, and the next console
//! to connect is caught up from it.

use std::io;
#[cfg(not(windows))]
use std::path::PathBuf;

use anyhow::{Context, Result};
use eew_backend::{BackendService, ClientSession, Served};
use eew_protocol::{
    BuildIdentity, Limits, OpaqueId, ProducerIdentity, ProtocolTimestamp, Sha256Hex,
};

/// Bounds this backend will not exceed, stated to every client that connects.
const LIMITS: Limits = Limits {
    maximum_message_bytes: 16_777_216,
    maximum_snapshot_products: 10_000,
    maximum_delta_changes: 1_024,
    maximum_waveform_viewport_samples: 262_144,
    journal_capacity: 100_000,
};

/// The default endpoint, per platform.
#[must_use]
pub fn default_endpoint() -> String {
    if cfg!(windows) {
        r"\\.\pipe\eew-local-client".to_owned()
    } else {
        "/tmp/eew-local-client.sock".to_owned()
    }
}

/// Runs the backend until the process is asked to stop.
///
/// # Errors
///
/// Returns the reason the endpoint could not be created or the service could
/// not be built. A client-side failure ends that session and is not an error
/// here: the daemon is expected to outlive whatever connects to it.
pub async fn run(endpoint: String, service_instance_id: String) -> Result<()> {
    let mut service = build_service(&service_instance_id)?;
    let mut listener = Endpoint::bind(&endpoint)
        .with_context(|| format!("binding the local endpoint at {endpoint}"))?;

    loop {
        let stream = match listener.accept().await {
            Ok(stream) => stream,
            Err(error) => {
                tracing::warn!(%error, "a client could not be accepted");
                continue;
            }
        };
        // One client at a time in this iteration. The session holds no global
        // state, so serving several is a matter of handing each a handle to the
        // service rather than a redesign (ADR-0036).
        match ClientSession::handshake(stream, &mut service).await {
            Ok(mut session) => {
                tracing::info!(
                    client = %session.client_instance_id(),
                    "a console connected"
                );
                loop {
                    match session.serve_next(&mut service).await {
                        Ok(Served::Finished) => {
                            tracing::info!("the console disconnected");
                            break;
                        }
                        Ok(_) => {}
                        Err(error) => {
                            // The session ends; the service does not. A console
                            // that dies must not take the backend with it.
                            tracing::warn!(%error, "the session ended");
                            break;
                        }
                    }
                }
            }
            Err(error) => tracing::warn!(%error, "a client was refused"),
        }
    }
}

fn build_service(service_instance_id: &str) -> Result<BackendService> {
    let producer = ProducerIdentity {
        component: "eewd".to_owned(),
        build: BuildIdentity {
            build_id: OpaqueId::new("build_id", format!("build.{}", env!("CARGO_PKG_VERSION")))
                .context("the build identifier is not a usable identity")?,
            commit_sha: option_env!("EEW_COMMIT_SHA")
                .unwrap_or("unknown")
                .to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            target: std::env::consts::ARCH.to_owned(),
            dirty: false,
        },
        // No configuration file participates in the bundled demo, so the
        // configuration digest is the digest of nothing rather than a value
        // implying a file that was read.
        configuration_sha256: Sha256Hex::parse(&"0".repeat(64)).map_err(|reason| {
            anyhow::anyhow!("the empty configuration digest is not a digest: {reason}")
        })?,
    };
    let origin = ProtocolTimestamp::parse("2026-08-20T00:00:00Z")
        .context("the demo origin instant is not a protocol timestamp")?;
    BackendService::new(service_instance_id, "epoch.1", producer, origin, LIMITS)
        .context("building the backend service")
}

/// The platform's local endpoint.
///
/// Split by `cfg` rather than abstracted behind a trait: there are exactly two
/// implementations, they differ only in how a connection is obtained, and the
/// session that consumes them is already generic over the stream.
struct Endpoint {
    #[cfg(windows)]
    name: String,
    #[cfg(windows)]
    server: Option<tokio::net::windows::named_pipe::NamedPipeServer>,
    #[cfg(not(windows))]
    listener: tokio::net::UnixListener,
    #[cfg(not(windows))]
    path: PathBuf,
}

#[cfg(windows)]
impl Endpoint {
    fn bind(endpoint: &str) -> Result<Self> {
        use tokio::net::windows::named_pipe::ServerOptions;
        let server = ServerOptions::new()
            .first_pipe_instance(true)
            .create(endpoint)
            .with_context(|| format!("creating the named pipe {endpoint}"))?;
        Ok(Self {
            name: endpoint.to_owned(),
            server: Some(server),
        })
    }

    async fn accept(&mut self) -> io::Result<tokio::net::windows::named_pipe::NamedPipeServer> {
        use tokio::net::windows::named_pipe::ServerOptions;
        // A named pipe instance *is* the connection once a client attaches, so
        // the next instance is created before this one is handed out. Creating
        // it afterwards leaves a window where a connecting client is refused.
        let current = self
            .server
            .take()
            .ok_or_else(|| io::Error::other("the endpoint has no pipe instance"))?;
        current.connect().await?;
        self.server = Some(ServerOptions::new().create(&self.name)?);
        Ok(current)
    }
}

#[cfg(not(windows))]
impl Endpoint {
    fn bind(endpoint: &str) -> Result<Self> {
        let path = PathBuf::from(endpoint);
        // A socket left behind by a previous run would refuse the bind. It is
        // removed only if nothing is listening on it, so a second daemon does
        // not silently steal the first one's endpoint.
        if path.exists() && std::os::unix::net::UnixStream::connect(&path).is_err() {
            std::fs::remove_file(&path)
                .with_context(|| format!("removing the stale socket at {endpoint}"))?;
        }
        let listener = tokio::net::UnixListener::bind(&path)
            .with_context(|| format!("binding the socket at {endpoint}"))?;
        Ok(Self { listener, path })
    }

    async fn accept(&mut self) -> io::Result<tokio::net::UnixStream> {
        let (stream, _address) = self.listener.accept().await?;
        Ok(stream)
    }
}

#[cfg(not(windows))]
impl Drop for Endpoint {
    fn drop(&mut self) {
        // Best effort: a socket file outliving its listener is confusing to the
        // next run, and failing to remove it is not worth failing shutdown for.
        let _removed = std::fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::{LIMITS, build_service, default_endpoint};

    #[test]
    fn the_default_endpoint_is_local_to_the_platform() {
        let endpoint = default_endpoint();
        if cfg!(windows) {
            assert!(
                endpoint.starts_with(r"\\.\pipe\"),
                "a Windows endpoint is a named pipe, not a port: {endpoint}"
            );
        } else {
            assert!(
                endpoint.starts_with('/'),
                "a Unix endpoint is a filesystem path, not a port: {endpoint}"
            );
        }
        // Whichever platform: nothing that could be reached over a network.
        assert!(!endpoint.contains("127.0.0.1"));
        assert!(!endpoint.contains("localhost"));
    }

    #[test]
    fn the_service_builds_and_states_its_bounds() {
        let mut service = build_service("service.test").expect("the service builds");
        let capabilities = service.capabilities();
        assert_eq!(
            capabilities.limits.maximum_message_bytes,
            LIMITS.maximum_message_bytes
        );
        // A client is told what it may send before it sends anything.
        assert!(capabilities.limits.maximum_delta_changes > 0);
        assert!(!service.snapshot().products.is_empty());
    }
}
