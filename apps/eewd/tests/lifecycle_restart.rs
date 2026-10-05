use sha2::{Digest, Sha256};
use std::{
    error::Error,
    fs,
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

struct Daemon(Child);
impl Drop for Daemon {
    fn drop(&mut self) {
        let _stop = self.0.kill();
        let _wait = self.0.wait();
    }
}
fn start(root: &Path, endpoint: &str) -> Result<Daemon, Box<dyn Error>> {
    start_with_predecessors(root, endpoint, &[])
}
fn start_with_predecessors(
    root: &Path,
    endpoint: &str,
    predecessors: &[&Path],
) -> Result<Daemon, Box<dyn Error>> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_eewd"));
    command
        .args(["--serve", "--endpoint", endpoint, "--lifecycle-root"])
        .arg(root)
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    for predecessor in predecessors {
        command.arg("--lifecycle-predecessor-root").arg(predecessor);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    Ok(Daemon(command.spawn()?))
}
fn await_anchor(daemon: &mut Daemon, path: &Path) -> Result<(), Box<dyn Error>> {
    let until = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(status) = daemon.0.try_wait()? {
            return Err(format!("daemon exited before anchor: {status}").into());
        }
        if path.exists() {
            return Ok(());
        }
        if Instant::now() >= until {
            return Err("daemon anchor timeout".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn daemon_reopens_registered_lifecycle_without_reinitializing() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::TempDir::new()?;
    let root = temp.path().join("lifecycle");
    let nonce = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    #[cfg(windows)]
    let endpoint = format!(
        r"\\.\pipe\eew-lifecycle-test-{}-{nonce}",
        std::process::id()
    );
    #[cfg(not(windows))]
    let endpoint = temp
        .path()
        .join(format!("lifecycle-{nonce}.sock"))
        .to_string_lossy()
        .into_owned();
    let mut first = start(&root, &endpoint)?;
    await_anchor(&mut first, &root.join("ack-0001.json"))?;
    let registration = fs::read(root.join("registration.json"))?;
    let decoded: serde_json::Value = serde_json::from_slice(&registration)?;
    let binary = fs::read(env!("CARGO_BIN_EXE_eewd"))?;
    let expected: Vec<u8> = Sha256::digest(binary).to_vec();
    assert_eq!(
        decoded["settings"]["producer"]["software_sha256"],
        serde_json::json!(expected)
    );
    let original_commit = fs::read(root.join("ledger/commit-00000000000000000001.json"))?;
    drop(first);
    #[cfg(not(windows))]
    if Path::new(&endpoint).exists() {
        fs::remove_file(&endpoint)?;
    }
    let mut second = start(&root, &endpoint)?;
    await_anchor(&mut second, &root.join("ack-0002.json"))?;
    assert_eq!(fs::read(root.join("registration.json"))?, registration);
    assert_eq!(
        fs::read(root.join("ledger/commit-00000000000000000001.json"))?,
        original_commit
    );
    let ack: serde_json::Value = serde_json::from_slice(&fs::read(root.join("ack-0002.json"))?)?;
    assert!(ack["head"]["sequence"].as_u64().ok_or("head sequence")? > 2);
    drop(second);
    let settings = serde_json::from_value::<eew_backend::lifecycle::BackendLifecycleSettings>(
        decoded["settings"].clone(),
    )?;
    let producer = settings.producer;
    let registration_hash =
        eew_domain::ContentHash::from_bytes(Sha256::digest(&registration).into());
    let head = serde_json::from_value(ack["head"].clone())?;
    let child = temp.path().join("successor");
    let snapshot = eew_backend::lifecycle::BackendLifecycle::continue_registered(
        &root,
        registration_hash,
        head,
        &[],
        &child,
        producer,
    )?;
    assert_eq!(snapshot.ledger().generation(), 1);
    let successor_authority = snapshot.authority_sha256();
    let successor_registration = fs::read(child.join("registration.json"))?;
    drop(snapshot);
    #[cfg(not(windows))]
    if Path::new(&endpoint).exists() {
        fs::remove_file(&endpoint)?;
    }
    let mut continued = start_with_predecessors(&child, &endpoint, &[&root])?;
    await_anchor(&mut continued, &child.join("ack-0001.json"))?;
    assert_eq!(
        fs::read(child.join("registration.json"))?,
        successor_registration
    );
    let continued_commit: serde_json::Value = serde_json::from_slice(&fs::read(
        child.join("ledger/commit-00000000000000000002.json"),
    )?)?;
    assert_eq!(
        continued_commit["authority_sha256"],
        serde_json::to_value(successor_authority)?
    );
    assert_eq!(continued_commit["operation"]["kind"], "recovery");
    assert_eq!(fs::read(root.join("registration.json"))?, registration);
    assert_eq!(
        fs::read(root.join("ledger/commit-00000000000000000001.json"))?,
        original_commit
    );
    drop(continued);
    Ok(())
}
