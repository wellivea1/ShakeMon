//! Real local endpoint boundaries; no provider or warning activation.

#[cfg(windows)]
async fn pipe_fault_stops_accepting(fault: super::PipeFault) {
    use std::time::Duration;
    let name = format!(r"\\.\pipe\{}", super::runtime_identity("endpoint-fault"));
    let mut endpoint = super::Endpoint::bind(&name).expect("bind actual pipe");
    endpoint.fault = Some(fault);
    let client = tokio::net::windows::named_pipe::ClientOptions::new()
        .open(&name)
        .expect("connect actual client");
    let service = super::build_service(
        "service.endpoint-fault",
        "epoch.endpoint-fault",
        None,
        std::sync::Arc::new(eew_core::SystemClock::new()),
    )
    .expect("authored service");
    let (execution, owner) = eew_backend::execution::ExecutionHandle::spawn(service);
    let outcome = tokio::time::timeout(
        Duration::from_secs(2),
        super::serve_clients(&mut endpoint, &execution, None),
    )
    .await
    .expect("listener failure must terminate instead of retrying");
    let error = outcome.expect_err("injected endpoint failure");
    assert!(format!("{error:#}").contains("injected"));
    assert!(error.to_string().contains("stopping the daemon"));
    assert_eq!(endpoint.accept_calls, 1, "do not retry or flood logs");
    drop(client);
    super::drain_execution_owner(execution, owner)
        .await
        .expect("drain after endpoint failure");
}

#[tokio::test]
async fn daemon_shutdown_closes_admission_and_waits_for_the_owner_to_drain() {
    let service = super::build_service(
        "service.endpoint-drain",
        "epoch.endpoint-drain",
        None,
        std::sync::Arc::new(eew_core::SystemClock::new()),
    )
    .expect("authored service");
    let (execution, owner) = eew_backend::execution::ExecutionHandle::spawn(service);
    let (closed, observed) = tokio::sync::oneshot::channel();
    let (release, released) = tokio::sync::oneshot::channel();
    let draining = tokio::spawn(async move {
        let service = owner.await.expect("actual owner sees closed admission");
        closed.send(()).expect("shutdown observer");
        released.await.expect("release outstanding drain");
        service
    });
    let shutdown = tokio::spawn(super::drain_execution_owner(execution, draining));
    tokio::time::timeout(std::time::Duration::from_secs(2), observed)
        .await
        .expect("admission must close")
        .expect("draining owner must not be aborted");
    assert!(!shutdown.is_finished(), "shutdown must await admitted work");
    release.send(()).expect("owner still draining");
    tokio::time::timeout(std::time::Duration::from_secs(2), shutdown)
        .await
        .expect("released shutdown finishes")
        .expect("join shutdown")
        .expect("orderly shutdown");
}

#[cfg(windows)]
#[tokio::test]
async fn pipe_connect_completion_failure_stops_the_actual_accept_loop() {
    pipe_fault_stops_accepting(super::PipeFault::Connect).await;
}

#[cfg(windows)]
#[tokio::test]
async fn pipe_replacement_failure_stops_the_actual_accept_loop() {
    pipe_fault_stops_accepting(super::PipeFault::Replacement).await;
}

#[cfg(windows)]
#[tokio::test]
async fn pipe_first_and_replacement_instances_are_same_user_byte_duplex() {
    use std::time::Duration;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::windows::named_pipe::{ClientOptions, PipeMode},
    };

    let name = format!(
        r"\\.\pipe\{}",
        super::runtime_identity("endpoint-replacement")
    );
    let mut endpoint = super::Endpoint::bind(&name).expect("bind first instance");
    tokio::time::timeout(Duration::from_secs(5), async {
        let mut peers = Vec::new();
        for request in [b"first".as_slice(), b"second".as_slice()] {
            let mut client = ClientOptions::new().open(&name).expect("open as owner");
            let mut server = endpoint.accept().await.expect("accept and replace");
            assert_eq!(server.info().expect("pipe info").mode, PipeMode::Byte);

            client.write_all(request).await.expect("client write");
            let mut received = [0; 6];
            let received = &mut received[..request.len()];
            server.read_exact(received).await.expect("server read");
            assert_eq!(received, request);

            server.write_all(b"ok").await.expect("server write");
            let mut response = [0; 2];
            client.read_exact(&mut response).await.expect("client read");
            assert_eq!(&response, b"ok");

            // Hold previous instances open to require the prepared replacement.
            peers.push((client, server));
        }
    })
    .await
    .expect("bounded first and replacement round trips");
}

#[cfg(windows)]
#[tokio::test]
async fn pipe_bind_refuses_an_occupied_name_and_preserves_the_listener() {
    use std::{io, time::Duration};
    use tokio::net::windows::named_pipe::ClientOptions;

    let name = format!(r"\\.\pipe\{}", super::runtime_identity("endpoint-occupied"));
    let mut original = super::Endpoint::bind(&name).expect("bind original listener");
    let refusal = super::Endpoint::bind(&name)
        .err()
        .expect("first-instance bind must refuse the occupied name");
    assert_eq!(
        refusal.downcast_ref::<io::Error>().map(io::Error::kind),
        Some(io::ErrorKind::PermissionDenied)
    );

    let _client = ClientOptions::new()
        .open(&name)
        .expect("owner can still open the original listener");
    tokio::time::timeout(Duration::from_secs(5), original.accept())
        .await
        .expect("bounded original accept")
        .expect("original listener remains usable");
}

#[cfg(unix)]
mod unix {
    use super::super::{Endpoint, SocketIdentity};
    use std::{
        fs,
        os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    };

    fn private_fixture() -> tempfile::TempDir {
        tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .expect("private fixture")
    }

    fn endpoint_name(path: &std::path::Path) -> &str {
        path.to_str().expect("UTF-8 fixture path")
    }

    fn object(path: &std::path::Path) -> (u64, u64) {
        let metadata = fs::symlink_metadata(path).expect("retained fixture");
        (metadata.dev(), metadata.ino())
    }

    #[tokio::test]
    async fn bind_preserves_files_directories_and_symlinks() {
        let directory = private_fixture();
        let target = directory.path().join("target");
        fs::write(&target, b"unrelated retained contents").expect("target");
        for kind in ["file", "directory", "symlink", "dangling-symlink"] {
            let path = directory.path().join(kind);
            match kind {
                "file" => fs::write(&path, b"must survive").expect("file"),
                "directory" => fs::create_dir(&path).expect("directory"),
                "symlink" => symlink(&target, &path).expect("symlink"),
                _ => symlink(directory.path().join("absent"), &path).expect("dangling symlink"),
            }
            let before = object(&path);
            assert!(Endpoint::bind(endpoint_name(&path)).is_err());
            assert_eq!(object(&path), before);
            if kind == "file" {
                assert_eq!(fs::read(&path).unwrap(), b"must survive");
            }
        }
        assert_eq!(fs::read(target).unwrap(), b"unrelated retained contents");
    }

    #[tokio::test]
    async fn bind_preserves_a_live_socket_and_its_connectivity() {
        let directory = private_fixture();
        let path = directory.path().join("live.sock");
        let listener = tokio::net::UnixListener::bind(&path).expect("original listener");
        let before = SocketIdentity::read(&path).unwrap();
        assert!(Endpoint::bind(endpoint_name(&path)).is_err());
        assert_eq!(SocketIdentity::read(&path).unwrap(), before);
        let client = tokio::net::UnixStream::connect(&path)
            .await
            .expect("still connects");
        let _accepted = listener
            .accept()
            .await
            .expect("original listener remains usable");
        drop(client);
    }

    #[tokio::test]
    async fn stale_owned_socket_requires_deliberate_cleanup() {
        let directory = private_fixture();
        let path = directory.path().join("stale.sock");
        drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
        let before = SocketIdentity::read(&path).unwrap();
        let error = Endpoint::bind(endpoint_name(&path))
            .err()
            .expect("stale path refused");
        assert!(error.to_string().contains("confirm it is unused"));
        assert_eq!(SocketIdentity::read(&path).unwrap(), before);
    }

    #[tokio::test]
    async fn drop_removes_its_own_socket_only() {
        let directory = private_fixture();
        let parent = directory.path().join("private");
        let path = parent.join("owned.sock");
        let endpoint = Endpoint::bind(endpoint_name(&path)).expect("bind");
        assert_eq!(
            fs::metadata(parent).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        drop(endpoint);
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn drop_preserves_replacement_files_sockets_directories_and_symlinks() {
        for kind in ["file", "socket", "directory", "symlink"] {
            let directory = private_fixture();
            let path = directory.path().join("replaced.sock");
            let endpoint = Endpoint::bind(endpoint_name(&path)).expect("bind original");
            fs::remove_file(&path).expect("unlink only the fixture's original socket");
            let mut replacement_listener = None;
            match kind {
                "file" => fs::write(&path, b"replacement must survive").unwrap(),
                "socket" => {
                    replacement_listener =
                        Some(std::os::unix::net::UnixListener::bind(&path).unwrap())
                }
                "directory" => fs::create_dir(&path).unwrap(),
                _ => {
                    let target = directory.path().join("unrelated-target");
                    fs::write(&target, b"target must survive").unwrap();
                    symlink(target, &path).unwrap();
                }
            }
            let before = object(&path);
            drop(endpoint);
            assert_eq!(object(&path), before);
            if kind == "file" {
                assert_eq!(fs::read(&path).unwrap(), b"replacement must survive");
            }
            if kind == "symlink" {
                assert_eq!(fs::read(&path).unwrap(), b"target must survive");
            }
            drop(replacement_listener);
        }
    }

    #[tokio::test]
    async fn unsafe_parent_permissions_do_not_delete_an_existing_socket() {
        let directory = private_fixture();
        let path = directory.path().join("retained.sock");
        drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
        let before = SocketIdentity::read(&path).unwrap();
        for mode in [0o755, 0o000] {
            fs::set_permissions(directory.path(), fs::Permissions::from_mode(mode)).unwrap();
            let refused = Endpoint::bind(endpoint_name(&path)).is_err();
            fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700)).unwrap();
            assert!(refused);
            assert_eq!(SocketIdentity::read(&path).unwrap(), before);
        }
    }

    #[tokio::test]
    async fn parent_symlink_is_refused_without_creating_an_endpoint() {
        let directory = private_fixture();
        let target = directory.path().join("target");
        fs::create_dir(&target).unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o700)).unwrap();
        let parent = directory.path().join("parent-link");
        symlink(&target, &parent).unwrap();
        assert!(Endpoint::bind(endpoint_name(&parent.join("client.sock"))).is_err());
        assert!(!target.join("client.sock").exists());
        assert!(
            fs::symlink_metadata(parent)
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }
}
