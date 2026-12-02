//! Rolling local successors for public regional ingress (ADR-0116).
//!
//! A supervisor runs one finite regional run after another. When a run stops
//! at its own bounds, the next run starts from it as a pinned, finalized
//! predecessor, with freshly written profiles that differ from the base only
//! in their run directory. Only profiles whose recorded `source_terms_id` the
//! operator lists as public may roll; signed capture successors are refused.
//! Finished runs are kept as a bounded ring. Every start, pin, finish and
//! deletion is appended to a durable ledger before the next step.

use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use eew_core::{Clock, ConfigValidationContext, MAX_CONFIGURATION_BYTES};
use eew_protocol::ProducerIdentity;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::watch;

use super::{
    MAX_DESCRIPTOR_BYTES, PredecessorInput, RegionalRunOptions, read_bounded, run_with_options,
};

pub const LEDGER_SCHEMA: &str = "eew.development-regional.rolling-ledger/1";
pub const LEDGER_FILE: &str = "rolling-ledger.jsonl";
const RUNS: &str = "runs";
/// Written in the first connection's run directory, which predecessor
/// recovery reads as the primary run root.
const RESULT_FILE: &str = "rolling-result.json";
const MIN_RETAINED_RUNS: usize = 2;
const MAX_RETAINED_RUNS: usize = 1_000;
const MAX_FAILURE_BACKOFF_MILLIS: u64 = 3_600_000;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RollingConfig {
    /// Owns `runs/` and the ledger. Nothing outside it is written or deleted.
    pub root: PathBuf,
    /// Operator-declared public, unrestricted `source_terms_id` values.
    pub public_source_terms: Vec<String>,
    /// Finished runs kept on disk, including the current predecessor.
    pub retained_runs: usize,
    /// Pause before a successor that follows a failed run.
    #[serde(default = "default_failure_backoff_millis")]
    pub failure_backoff_millis: u64,
    /// Stop after this many runs in this process (bounded trials and tests).
    #[serde(default)]
    pub maximum_runs: Option<u64>,
}

const fn default_failure_backoff_millis() -> u64 {
    30_000
}

impl RollingConfig {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.root.is_absolute(),
            "rolling root must be an absolute path"
        );
        ensure!(
            (MIN_RETAINED_RUNS..=MAX_RETAINED_RUNS).contains(&self.retained_runs),
            "rolling retention must keep between {MIN_RETAINED_RUNS} and {MAX_RETAINED_RUNS} runs"
        );
        ensure!(
            !self.public_source_terms.is_empty()
                && self
                    .public_source_terms
                    .iter()
                    .all(|terms| !terms.trim().is_empty()),
            "rolling needs at least one operator-declared public source terms identity"
        );
        ensure!(
            self.failure_backoff_millis <= MAX_FAILURE_BACKOFF_MILLIS,
            "rolling failure back-off must not exceed one hour"
        );
        ensure!(
            self.maximum_runs != Some(0),
            "rolling maximum runs must be positive when set"
        );
        Ok(())
    }
}

/// Run options applied to every run; the supervisor owns the predecessor.
#[derive(Clone, Copy, Debug, Default)]
pub struct RollingRunOptions {
    pub working_retirement: bool,
    pub checkpoint: bool,
    pub shadow_dsp: bool,
    pub station_motion: bool,
    pub journal_segment_bytes: Option<usize>,
}

/// One base profile, checked once before any contact.
struct BaseProfile {
    connection: String,
    index: usize,
    text: String,
    data_directory: String,
}

fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn base_profiles(descriptor: &Value, public: &[String]) -> Result<Vec<BaseProfile>> {
    let connections = descriptor["connections"]
        .as_array()
        .context("rolling descriptor has no connections")?;
    let mut profiles = Vec::new();
    for connection in connections {
        let id = connection["id"]
            .as_str()
            .context("rolling connection id")?
            .to_owned();
        ensure!(
            connection
                .get("verified_capture_successors")
                .and_then(Value::as_array)
                .is_none_or(Vec::is_empty),
            "rolling successors replace signed capture successors; remove them from connection {id}"
        );
        for (index, pin) in connection["profiles"]
            .as_array()
            .context("rolling connection profiles")?
            .iter()
            .enumerate()
        {
            let path = PathBuf::from(pin["path"].as_str().context("rolling profile path")?);
            let bytes = read_bounded(&path, MAX_CONFIGURATION_BYTES)?;
            ensure!(
                pin["sha256"].as_str() == Some(sha256(&bytes).as_str()),
                "rolling profile differs from its pin: {}",
                path.display()
            );
            let text = String::from_utf8(bytes).context("rolling profile is not UTF-8")?;
            let parsed: toml::Value = toml::from_str(&text).context("rolling profile TOML")?;
            let terms = parsed
                .get("capture")
                .and_then(|capture| capture.get("integration"))
                .and_then(|integration| integration.get("source_terms_id"))
                .and_then(toml::Value::as_str)
                .context("rolling profile records no source terms identity")?;
            ensure!(
                public.iter().any(|allowed| allowed == terms),
                "rolling is limited to operator-declared public source terms; profile {} records {terms}",
                path.display()
            );
            let directory = parsed
                .get("capture")
                .and_then(|capture| capture.get("data_directory"))
                .context("rolling profile has no data directory")?;
            ensure!(
                directory.get("kind").and_then(toml::Value::as_str) == Some("absolute"),
                "rolling profiles need an absolute data directory"
            );
            let data_directory = directory
                .get("path")
                .and_then(toml::Value::as_str)
                .context("rolling profile data directory path")?
                .to_owned();
            ensure!(
                text.matches(data_directory.as_str()).count() == 1,
                "rolling needs the profile's data directory written once in plain form"
            );
            profiles.push(BaseProfile {
                connection: id.clone(),
                index,
                text,
                data_directory,
            });
        }
    }
    ensure!(!profiles.is_empty(), "rolling descriptor has no profiles");
    Ok(profiles)
}

fn run_folder(root: &Path, sequence: u64) -> PathBuf {
    root.join(RUNS).join(format!("{sequence:06}"))
}

fn toml_path(path: &Path) -> Result<String> {
    let text = path
        .to_str()
        .context("rolling paths must be UTF-8")?
        .replace('\\', "/");
    ensure!(
        !text.contains('"'),
        "rolling paths must not contain quotation marks"
    );
    Ok(text)
}

/// Writes the successor's profiles and descriptor inside its own run folder.
fn write_successor(
    base: &Value,
    profiles: &[BaseProfile],
    root: &Path,
    sequence: u64,
) -> Result<(PathBuf, String, PathBuf)> {
    let folder = run_folder(root, sequence);
    ensure!(
        !folder.exists(),
        "rolling run folder already exists: {}",
        folder.display()
    );
    fs::create_dir_all(&folder)?;
    let mut descriptor = base.clone();
    let mut primary = None;
    for profile in profiles {
        let parent = folder.join(&profile.connection);
        fs::create_dir_all(&parent)?;
        let leaf = Path::new(&profile.data_directory)
            .file_name()
            .context("rolling data directory has no final component")?;
        let run_directory = parent.join(leaf);
        primary.get_or_insert_with(|| run_directory.clone());
        let next = toml_path(&run_directory)?;
        let text = profile.text.replacen(&profile.data_directory, &next, 1);
        let path = folder.join(format!(
            "profile-{}-{}.toml",
            profile.connection, profile.index
        ));
        fs::write(&path, &text)?;
        let pins = descriptor["connections"]
            .as_array_mut()
            .context("rolling connections")?
            .iter_mut()
            .find(|connection| connection["id"] == profile.connection.as_str())
            .context("rolling connection disappeared")?["profiles"]
            .as_array_mut()
            .context("rolling profile pins")?;
        pins[profile.index] = json!({"path": path, "sha256": sha256(text.as_bytes())});
    }
    let bytes = serde_json::to_vec_pretty(&descriptor)?;
    let path = folder.join("descriptor.json");
    fs::write(&path, &bytes)?;
    Ok((
        path,
        sha256(&bytes),
        primary.context("rolling descriptor has no profiles")?,
    ))
}

struct Ledger {
    path: PathBuf,
}

impl Ledger {
    fn append(&self, mut row: Value) -> Result<()> {
        row["schema_version"] = json!(LEDGER_SCHEMA);
        let mut line = serde_json::to_vec(&row)?;
        line.push(b'\n');
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .with_context(|| format!("open rolling ledger {}", self.path.display()))?;
        file.write_all(&line)?;
        file.sync_all()?;
        Ok(())
    }

    fn rows(&self) -> Result<Vec<Value>> {
        if !self.path.exists() {
            return Ok(Vec::new());
        }
        fs::read_to_string(&self.path)?
            .lines()
            .map(|line| serde_json::from_str(line).context("rolling ledger row"))
            .collect()
    }
}

/// Where a restarted supervisor continues: the next sequence and the last
/// cleanly finished run, when the run after it never started or finished.
fn resume(ledger: &Ledger) -> Result<(u64, Option<PredecessorInput>)> {
    let rows = ledger.rows()?;
    let Some(last) = rows.iter().rev().find(|row| row["sequence"].is_u64()) else {
        return Ok((0, None));
    };
    let sequence = last["sequence"].as_u64().context("rolling sequence")?;
    let next = sequence
        .checked_add(1)
        .context("rolling sequence overflow")?;
    if last["event"] != "run_finished" || last["status"] != "stopped" {
        // An interrupted or failed run is never pinned; the successor starts cold.
        return Ok((next, None));
    }
    let result = PathBuf::from(last["result"].as_str().context("rolling result path")?);
    let expected = last["result_sha256"]
        .as_str()
        .context("rolling result hash")?
        .to_owned();
    let bytes = read_bounded(&result, super::MAX_RESULT_BYTES)?;
    if sha256(&bytes) != expected {
        bail!("rolling predecessor result changed after it was recorded");
    }
    Ok((
        next,
        Some(PredecessorInput {
            result,
            sha256: expected,
        }),
    ))
}

fn folder_bytes(path: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(path) else {
        return 0;
    };
    entries
        .flatten()
        .map(|entry| match entry.file_type() {
            Ok(kind) if kind.is_dir() => folder_bytes(&entry.path()),
            Ok(kind) if kind.is_file() => entry.metadata().map_or(0, |m| m.len()),
            _ => 0,
        })
        .sum()
}

/// Deletes whole finished run folders beyond the ring, oldest first. Only
/// six-digit folders under the rolling root are candidates.
fn prune(root: &Path, keep: usize, current: u64, ledger: &Ledger) -> Result<()> {
    let mut finished = fs::read_dir(root.join(RUNS))?
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            (name.len() == 6 && name.bytes().all(|b| b.is_ascii_digit()))
                .then(|| name.parse::<u64>().ok())
                .flatten()
        })
        .filter(|sequence| *sequence <= current)
        .collect::<Vec<_>>();
    finished.sort_unstable();
    let excess = finished.len().saturating_sub(keep);
    for sequence in finished.into_iter().take(excess) {
        let folder = run_folder(root, sequence);
        let result_sha256 = ledger
            .rows()?
            .into_iter()
            .find(|row| row["event"] == "run_finished" && row["sequence"] == sequence)
            .map(|row| row["result_sha256"].clone());
        let bytes = folder_bytes(&folder);
        ledger.append(json!({"event":"run_pruned","pruned_sequence":sequence,
            "folder":folder,"result_sha256":result_sha256,"bytes":bytes}))?;
        fs::remove_dir_all(&folder)
            .with_context(|| format!("delete rolling run {}", folder.display()))?;
    }
    Ok(())
}

async fn pause(duration: Duration, shutdown: &mut watch::Receiver<bool>) {
    if *shutdown.borrow() {
        return;
    }
    tokio::select! {
        () = tokio::time::sleep(duration) => {}
        _ = shutdown.changed() => {}
    }
}

/// Runs finite regional runs back to back until shutdown, a refusal, an
/// authority failure or the configured run limit.
pub async fn run_rolling(
    base: &Path,
    context: &ConfigValidationContext,
    producer: ProducerIdentity,
    clock: Arc<dyn Clock>,
    shutdown: watch::Receiver<bool>,
    options: RollingRunOptions,
    rolling: &RollingConfig,
) -> Result<Value> {
    let runs_shutdown = shutdown.clone();
    run_rolling_with(base, shutdown, options, rolling, |path, run_options| {
        let (producer, clock, shutdown) =
            (producer.clone(), clock.clone(), runs_shutdown.clone());
        async move {
            run_with_options(&path, context, producer, clock, shutdown, run_options).await
        }
    })
    .await
}

/// The rolling supervisor with the caller running each run, for example a
/// serving daemon that attaches each run's views to its console.
pub async fn run_rolling_with<F, Fut>(
    base: &Path,
    mut shutdown: watch::Receiver<bool>,
    options: RollingRunOptions,
    rolling: &RollingConfig,
    mut run: F,
) -> Result<Value>
where
    F: FnMut(PathBuf, RegionalRunOptions) -> Fut,
    Fut: std::future::Future<Output = Result<Value>>,
{
    rolling.validate()?;
    let base_bytes = read_bounded(base, MAX_DESCRIPTOR_BYTES)?;
    let descriptor: Value = serde_json::from_slice(&base_bytes)?;
    let profiles = base_profiles(&descriptor, &rolling.public_source_terms)?;
    fs::create_dir_all(rolling.root.join(RUNS))?;
    let ledger = Ledger {
        path: rolling.root.join(LEDGER_FILE),
    };
    let (mut sequence, mut predecessor) = resume(&ledger)?;
    if !options.working_retirement {
        // Without native working state every run starts cold by design.
        predecessor = None;
    }
    ledger.append(json!({"event":"supervisor_started","base_descriptor":base,
        "base_descriptor_sha256":sha256(&base_bytes),"first_sequence":sequence,
        "public_source_terms":rolling.public_source_terms,"retained_runs":rolling.retained_runs,
        "working_state":options.working_retirement,"continuation":"local_public_terms"}))?;
    let mut runs = 0_u64;
    let mut stop_reason = "shutdown";
    loop {
        if *shutdown.borrow() {
            break;
        }
        if rolling.maximum_runs.is_some_and(|limit| runs >= limit) {
            stop_reason = "maximum_runs";
            break;
        }
        let (path, descriptor_sha256, primary) =
            write_successor(&descriptor, &profiles, &rolling.root, sequence)?;
        ledger.append(json!({"event":"run_started","sequence":sequence,"descriptor":path,
            "descriptor_sha256":descriptor_sha256,
            "predecessor":predecessor.as_ref().map(|p| json!({"result":p.result,"sha256":p.sha256}))}))?;
        let outcome = run(
            path.clone(),
            RegionalRunOptions {
                working_retirement: options.working_retirement,
                predecessor: predecessor.clone(),
                checkpoint: options.checkpoint,
                shadow_dsp: options.shadow_dsp,
                station_motion: options.station_motion,
                journal_segment_bytes: options.journal_segment_bytes,
            },
        )
        .await;
        runs += 1;
        let result = match outcome {
            Ok(result) => result,
            Err(error) => {
                ledger.append(json!({"event":"run_refused","sequence":sequence,
                    "error":format!("{error:#}")}))?;
                return Err(error.context(format!("rolling run {sequence} was refused")));
            }
        };
        let bytes = serde_json::to_vec_pretty(&result)?;
        let result_path = primary.join(RESULT_FILE);
        fs::write(&result_path, &bytes)?;
        let status = result["status"].as_str().unwrap_or("unknown").to_owned();
        ledger.append(
            json!({"event":"run_finished","sequence":sequence,"status":status,
            "result":result_path,"result_sha256":sha256(&bytes),
            "authority_failure":result["authority_failure"]}),
        )?;
        prune(&rolling.root, rolling.retained_runs, sequence, &ledger)?;
        sequence = sequence
            .checked_add(1)
            .context("rolling sequence overflow")?;
        if status == "stopped" {
            predecessor = options.working_retirement.then(|| PredecessorInput {
                result: result_path,
                sha256: sha256(&bytes),
            });
        } else {
            predecessor = None;
            if !result["authority_failure"].is_null() {
                stop_reason = "authority_failure";
                break;
            }
            pause(
                Duration::from_millis(rolling.failure_backoff_millis),
                &mut shutdown,
            )
            .await;
        }
    }
    ledger.append(
        json!({"event":"supervisor_stopped","reason":stop_reason,"runs":runs,
        "next_sequence":sequence}),
    )?;
    Ok(
        json!({"schema_version":"eew.development-regional.rolling-result/1",
        "status":"stopped","reason":stop_reason,"runs":runs,"next_sequence":sequence,
        "ledger":ledger.path,"continuation":"local_public_terms",
        "continuous_runtime":false,"warning_capability":false,
        "qualification":"rolling finite development runs with cold finalized-predecessor starts; the gap at each run boundary is recorded by the runs themselves; no continuity, latency or warning qualification"}),
    )
}

#[cfg(test)]
mod tests {
    use super::{Ledger, RollingConfig, resume, sha256};
    use serde_json::json;

    fn config(root: &std::path::Path) -> RollingConfig {
        RollingConfig {
            root: root.to_path_buf(),
            public_source_terms: vec!["public-terms".to_owned()],
            retained_runs: 2,
            failure_backoff_millis: 0,
            maximum_runs: None,
        }
    }

    #[test]
    fn configuration_refuses_unsafe_rings_and_undeclared_terms() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        config(root.path()).validate()?;
        let mut one = config(root.path());
        one.retained_runs = 1;
        let mut empty = config(root.path());
        empty.public_source_terms = vec![" ".to_owned()];
        let mut relative = config(root.path());
        relative.root = "relative/rolling".into();
        let mut zero = config(root.path());
        zero.maximum_runs = Some(0);
        let mut slow = config(root.path());
        slow.failure_backoff_millis = 3_600_001;
        for refused in [one, empty, relative, zero, slow] {
            assert!(refused.validate().is_err());
        }
        Ok(())
    }

    #[test]
    fn a_restart_pins_only_a_cleanly_finished_unchanged_run() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let ledger = Ledger {
            path: root.path().join("ledger.jsonl"),
        };
        assert_eq!(resume(&ledger)?.0, 0);

        let result = root.path().join("rolling-result.json");
        std::fs::write(&result, b"{\"status\":\"stopped\"}")?;
        let digest = sha256(b"{\"status\":\"stopped\"}");
        ledger.append(json!({"event":"run_started","sequence":4}))?;
        ledger.append(
            json!({"event":"run_finished","sequence":4,"status":"stopped",
            "result":result,"result_sha256":digest}),
        )?;
        let (next, predecessor) = resume(&ledger)?;
        assert_eq!(next, 5);
        assert_eq!(predecessor.map(|p| p.sha256), Some(digest.clone()));

        // A run that started but never finished is never pinned.
        ledger.append(json!({"event":"run_started","sequence":5}))?;
        let (next, predecessor) = resume(&ledger)?;
        assert_eq!(next, 6);
        assert!(predecessor.is_none());

        // A failed run is never pinned either.
        ledger.append(
            json!({"event":"run_finished","sequence":6,"status":"failed",
            "result":result,"result_sha256":digest}),
        )?;
        assert!(resume(&ledger)?.1.is_none());

        // A pinned result that changed on disk stops the restart.
        ledger.append(
            json!({"event":"run_finished","sequence":7,"status":"stopped",
            "result":result,"result_sha256":digest}),
        )?;
        std::fs::write(&result, b"{\"status\":\"changed\"}")?;
        assert!(resume(&ledger).is_err());
        Ok(())
    }
}
