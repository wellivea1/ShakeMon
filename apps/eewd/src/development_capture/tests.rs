use super::*;
use eew_ingest::{
    BoundedHttpsAttempt, BoundedHttpsEvidence, BoundedHttpsFailure, BoundedHttpsPhaseTimings,
    BoundedHttpsRequest,
};
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use tempfile::TempDir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

struct FailedTransport {
    calls: Arc<AtomicUsize>,
}

impl LiveStationXmlAttemptTransport for FailedTransport {
    fn transport_kind(&self) -> eew_core::LiveStationXmlTransportKind {
        eew_core::LiveStationXmlTransportKind::InjectedLocalFixture
    }
    fn transport_monotonic_nanos(&self) -> u64 {
        1000
    }
    fn execute(&mut self, request: &BoundedHttpsRequest) -> BoundedHttpsAttempt {
        self.calls.fetch_add(1, Ordering::SeqCst);
        BoundedHttpsAttempt {
            evidence: BoundedHttpsEvidence {
                requested_host: request.host.clone(),
                requested_url: request.url.clone(),
                resolved_address_count: 0,
                selected_address_is_first: false,
                connected_peer_matches_selected: false,
                dns_queries: 0,
                address_attempts: 0,
                connections_opened: 0,
                tls_protocol: None,
                tls_cipher_suite: None,
                alpn_protocol: None,
                peer_certificate_sha256: None,
                redirects_followed: 0,
                retries: 0,
                proxy_used: false,
                plaintext_fallback: false,
                connection_reused: false,
                http_bytes_received: 0,
                phases: BoundedHttpsPhaseTimings::default(),
            },
            result: Err(BoundedHttpsFailure::new_for_test("fixture_failure")),
        }
    }
}

fn config(directory: &TempDir, port: u16) -> Result<ValidatedConfig> {
    let text = include_str!("../../../../config/development_capture.example.toml")
        .replace("enabled = false\nid", "enabled = true\nid")
        .replace("provider.invalid", "127.0.0.1")
        .replace("port = 18000", &format!("port = {port}"))
        .replace("network = \"FR\"", "network = \"XF\"")
        .replace("station = \"ABJF\"", "station = \"DIF01\"")
        .replace(
            "protocol = \"v3\"",
            "protocol = \"v4\"\nuser_agent = \"fixture/1\"",
        )
        .replace("00HHZ.D", "00_HHZ.D")
        .replace("experimental-eew/development-run", "run")
        .replace("max_records = 8", "max_records = 1")
        .replace(
            "[live_stationxml]\nenabled = false",
            r#"[live_stationxml]
enabled = true
[live_stationxml.development]
host = "metadata.invalid"
provider_id = "fixture-metadata"
rights_reference = "authored fixture"
refresh_interval_millis = 10000
stale_after_millis = 20000
maximum_attempts = 1
maximum_document_bytes = 65536
request_timeout_millis = 2000"#,
        );
    Ok(ValidatedConfig::from_toml_bytes(
        text.as_bytes(),
        &eew_core::ConfigValidationContext::new(None, directory.path().to_path_buf()),
    )?)
}

#[tokio::test]
async fn metadata_transport_failure_preserves_a_real_socket_raw_capture() -> Result<()> {
    let directory = TempDir::new()?;
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let config = config(&directory, listener.local_addr()?.port())?;
    let calls = Arc::new(AtomicUsize::new(0));
    let server_calls = Arc::clone(&calls);
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await?;
        for expected in [
            "HELLO",
            "SLPROTO 4.0",
            "USERAGENT fixture/1",
            "STATION XF_DIF01",
            "SELECT 00_HHZ.D",
            "DATA",
            "END",
        ] {
            let mut line = Vec::new();
            while !line.ends_with(b"\r\n") {
                line.push(stream.read_u8().await?);
                assert!(line.len() <= 1024);
            }
            assert_eq!(&line[..line.len() - 2], expected.as_bytes());
            if expected == "HELLO" {
                stream
                    .write_all(b"SeedLink v4.0 SLPROTO:4.0\r\nLocal authored fixture\r\n")
                    .await?;
            } else if expected != "END" {
                stream.write_all(b"OK\r\n").await?;
            }
        }
        tokio::time::timeout(Duration::from_secs(2), async {
            while server_calls.load(Ordering::SeqCst) == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await?;
        let payload = include_bytes!(
            "../../../../tests/fixtures/miniseed-differential/v1/records/v3-int16.mseed"
        );
        let mut frame = b"SE3D".to_vec();
        frame.extend_from_slice(&u32::try_from(payload.len())?.to_le_bytes());
        frame.extend_from_slice(&1_u64.to_le_bytes());
        frame.push(8);
        frame.extend_from_slice(b"XF_DIF01");
        frame.extend_from_slice(payload);
        stream.write_all(&frame).await?;
        Ok::<_, anyhow::Error>(())
    });
    let (_stop, stopped) = watch::channel(false);
    let result = run_with_transport(
        &config,
        Arc::new(eew_core::SystemClock::new()),
        stopped,
        Ok(FailedTransport {
            calls: Arc::clone(&calls),
        }),
        None,
        None,
    )
    .await?;
    server.await??;
    assert_eq!(result.capture.read_back_verified_records, Some(1));
    assert_eq!(result.capture.failure_category, None);
    let metadata = result.metadata.context("metadata result")?;
    assert_eq!(metadata.failure_category, None);
    let refresh = metadata.refresh.context("refresh result")?;
    assert_eq!(refresh.attempts, 1);
    assert_eq!(refresh.failed_attempts, 1);
    assert!(refresh.store_verification.is_some());
    assert_eq!(
        metadata
            .normalization
            .context("normalization summary")?
            .metadata_pins_unavailable,
        1
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(directory.path().join("run/metadata-result.json").is_file());
    Ok(())
}

#[tokio::test]
async fn operator_stop_prevents_both_provider_contacts() -> Result<()> {
    let directory = TempDir::new()?;
    let config = config(&directory, 7)?;
    let calls = Arc::new(AtomicUsize::new(0));
    let (_stop, stopped) = watch::channel(true);
    let result = run_with_transport(
        &config,
        Arc::new(eew_core::SystemClock::new()),
        stopped,
        Ok(FailedTransport {
            calls: Arc::clone(&calls),
        }),
        Some(eew_protocol::ProducerIdentity {
            component: "eewd".to_owned(),
            build: eew_protocol::BuildIdentity {
                build_id: eew_protocol::OpaqueId::new("build_id", "build.test")?,
                commit_sha: "0".repeat(40),
                version: "0.1.0".to_owned(),
                target: "test".to_owned(),
                dirty: true,
            },
            configuration_sha256: eew_protocol::Sha256Hex::parse(&"0".repeat(64))
                .map_err(anyhow::Error::msg)?,
        }),
        None,
    )
    .await?;
    assert!(!result.capture.provider_contact_attempted);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        result
            .station_processing
            .as_ref()
            .context("station summary")?
            .retained_products,
        0
    );
    assert_eq!(
        fs::read(
            directory
                .path()
                .join("run/station-processing/products.json")
        )?,
        b"[]"
    );
    assert_eq!(
        result
            .metadata
            .context("metadata")?
            .refresh
            .context("refresh")?
            .attempts,
        0
    );
    Ok(())
}
