//! A separately built eewctl process checks the original authored policy output.
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    error::Error,
    fs,
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

fn command(program: &Path) -> Command {
    let mut cmd = Command::new(program);
    cmd.stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    cmd
}
struct Relay(Child);
impl Drop for Relay {
    fn drop(&mut self) {
        let _killed = self.0.kill();
        let _waited = self.0.wait();
    }
}

pub(super) fn check(
    receiver: &Path,
    root: &Path,
    files: &[&str],
    terminal: &str,
) -> Result<(), Box<dyn Error>> {
    let key = root.join("local-test.pk8");
    let out = command(receiver)
        .args(["--json", "development-signing-key", "--output"])
        .arg(&key)
        .output()?;
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let public: Value = serde_json::from_slice(&out.stdout)?;
    #[cfg(windows)]
    let endpoint = format!(
        r"\\.\pipe\eew-policy-fixture-{}-{terminal}",
        std::process::id()
    );
    #[cfg(unix)]
    let socket_root = tempfile::tempdir()?;
    #[cfg(unix)]
    let endpoint = socket_root
        .path()
        .join("relay.sock")
        .to_str()
        .ok_or("socket path")?
        .to_owned();
    let mut cmd = command(Path::new(env!("CARGO_BIN_EXE_eewd")));
    cmd.args([
        "--serve",
        "--endpoint",
        &endpoint,
        "--development-signing-key",
    ])
    .arg(key);
    let mut expected = Vec::new();
    let mut heads = BTreeMap::new();
    let mut archive = Sha256::new();
    archive.update(b"recorded-regional-policy-relay/1\0");
    for file in files {
        let path = root.join(file);
        let bytes = fs::read(&path)?;
        let pin = format!("{:x}", Sha256::digest(&bytes));
        archive.update(pin.as_bytes());
        cmd.arg("--recorded-policy-file").arg(&path).arg(pin);
        for line in bytes.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
            let row: Value = serde_json::from_slice(line)?;
            if row["record_type"] == "native_observed_policy_update" {
                for p in row["products"].as_array().ok_or("policy products")? {
                    heads.insert(
                        p["product_id"].as_str().ok_or("product id")?.to_owned(),
                        p.clone(),
                    );
                }
                expected.push((row["processing_clock"].clone(), heads.clone()));
            }
        }
    }
    let epoch = format!("recorded-policy.{:x}", archive.finalize());
    let log = root.join("relay.log");
    let mut relay = Relay(
        cmd.stdout(Stdio::null())
            .stderr(Stdio::from(fs::File::create(&log)?))
            .spawn()?,
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        #[cfg(windows)]
        let ready = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&endpoint)
            .is_ok();
        #[cfg(unix)]
        let ready = std::os::unix::net::UnixStream::connect(&endpoint).is_ok();
        if ready {
            break;
        }
        if relay.0.try_wait()?.is_some() || Instant::now() >= deadline {
            return Err(format!("relay not ready: {}", fs::read_to_string(&log)?).into());
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    let receive =
        |file: &str, updates: usize, exact: Option<usize>| -> Result<Vec<Value>, Box<dyn Error>> {
            let transcript = root.join(file);
            let mut receiver = command(receiver);
            receiver
                .args([
                    "--json",
                    "decision",
                    "receive-shadow",
                    "--endpoint",
                    &endpoint,
                    "--trusted-key",
                    public["public_key_hex"].as_str().ok_or("public pin")?,
                    "--output",
                ])
                .arg(&transcript)
                .args([
                    "--maximum-updates",
                    &updates.to_string(),
                    "--deadline-millis",
                    "90000",
                ]);
            if let Some(cut) = exact {
                receiver.args([
                    "--recorded-policy-cut",
                    &cut.to_string(),
                    "--recorded-policy-epoch",
                    &epoch,
                ]);
            }
            let out = receiver.output()?;
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            Ok(fs::read_to_string(transcript)?
                .lines()
                .map(serde_json::from_str)
                .collect::<Result<Vec<_>, _>>()?)
        };
    let rows = receive("independent-receiver.jsonl", expected.len(), None)?;
    let mut observed = 0;
    let mut actions = std::collections::BTreeSet::new();
    for received in &rows {
        if received["adopted"] != true {
            continue;
        }
        let msg: Value =
            serde_json::from_str(received["wire"]["message_utf8"].as_str().ok_or("wire")?)?;
        let (clock, original) = expected.get(observed).ok_or("extra cut")?;
        let wire = msg["products"]
            .as_array()
            .ok_or("snapshot products")?
            .iter()
            .map(|p| Ok((p["product_id"].as_str().ok_or("id")?.to_owned(), p.clone())))
            .collect::<Result<BTreeMap<_, _>, Box<dyn Error>>>()?;
        assert_eq!(&wire, original);
        assert_eq!(msg["clock"]["replay_position_ns"], clock["monotonic"]);
        let preview = original
            .values()
            .find(|p| p["payload_schema_version"] == eew_backend::site::policy::PREVIEW_SCHEMA)
            .ok_or("preview")?;
        let projection = &received["recorded_policy"][0];
        assert_eq!(
            projection["recorded_history"],
            preview["payload"]["history"]
        );
        assert_eq!(projection["evaluation_custody"], "complete");
        for record in projection["recorded_history"].as_array().ok_or("records")? {
            actions.insert(record["action"].as_str().ok_or("action")?.to_owned());
        }
        observed += 1;
    }
    assert_eq!(observed, expected.len());
    assert!(
        actions.contains("issue") && actions.contains(terminal),
        "{actions:?}"
    );
    // A new process joins the already-finalized source. Its first fresh
    // snapshot must include the original final cancellation or expiry history.
    let restarted = receive("restarted-receiver.jsonl", 1, None)?;
    let last = rows
        .iter()
        .rev()
        .find(|r| r["adopted"] == true)
        .ok_or("final cut")?;
    let recovered = restarted
        .iter()
        .find(|r| r["adopted"] == true)
        .ok_or("reconstructed cut")?;
    assert_eq!(last["recorded_policy"], recovered["recorded_policy"]);
    assert_eq!(last["logical_sequence"], recovered["logical_sequence"]);
    assert_ne!(
        last["wire"]["session_nonce"],
        recovered["wire"]["session_nonce"]
    );

    // Even after the shared playback ends, two independent exact sessions
    // recover a contiguous tail starting behind its terminal cut.
    let first_index = expected.len().checked_sub(3).ok_or("three original cuts")?;
    let prefix = receive("exact-receiver.jsonl", 1, Some(first_index))?;
    let next = &prefix.last().ok_or("exact transcript footer")?["recorded_policy_next"];
    assert_eq!(next["stream_epoch"], epoch);
    let next_index = usize::try_from(next["cut"].as_u64().ok_or("next exact cut")?)?;
    assert_eq!(next_index, first_index + 1);
    let suffix = receive("exact-restarted-receiver.jsonl", 2, Some(next_index))?;
    let originals = rows
        .iter()
        .filter(|r| r["adopted"] == true)
        .skip(first_index);
    let exact = prefix
        .iter()
        .chain(&suffix)
        .filter(|r| r["adopted"] == true)
        .collect::<Vec<_>>();
    assert_eq!(exact.len(), 3);
    for (relative, (row, prior)) in exact.into_iter().zip(originals).enumerate() {
        let message: Value =
            serde_json::from_str(row["wire"]["message_utf8"].as_str().ok_or("exact wire")?)?;
        let prior_message: Value = serde_json::from_str(
            prior["wire"]["message_utf8"]
                .as_str()
                .ok_or("reference wire")?,
        )?;
        assert!(
            message["message_id"]
                .as_str()
                .ok_or("exact message identity")?
                .starts_with(&format!("policy.row.{}.after.", first_index + relative))
        );
        for field in ["data_time_utc", "replay_position_ns"] {
            assert_eq!(message["clock"][field], prior_message["clock"][field]);
        }
        assert_eq!(message["products"], prior_message["products"]);
        assert_eq!(row["recorded_policy"], prior["recorded_policy"]);
    }
    Ok(())
}
