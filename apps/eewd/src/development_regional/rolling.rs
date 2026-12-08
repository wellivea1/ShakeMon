//! Rolling local successors for public regional ingress (ADR-0116).
//!
//! A supervisor runs one finite regional run after another. When a run stops
//! at its own bounds, the next run starts from it as a pinned, finalized
//! predecessor, with freshly written profiles that differ from the base only
//! in their run directory. Only profiles whose recorded `source_terms_id` the
//! operator lists as public may roll; signed capture successors are refused.
//! Finished runs are kept as a bounded ring. Every start, pin, finish and
//! deletion is appended to a durable ledger before the next step.
//!
//! With `follow_saved_site` (ADR-0117) each run evaluates the user's saved
//! site: the base descriptor's site policy is rewritten with that site and
//! pinned in the run's own folder. When the saved site changes, the current
//! run stops cleanly, at most once per `minimum_site_rotation_millis`, and
//! its successor pins the new site. The ledger records only the site's
//! identity, revision and digest, never its coordinates.

use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use eew_backend::site::policy::RecordedObservedPolicy;
use eew_core::{Clock, ConfigValidationContext, MAX_CONFIGURATION_BYTES};
use eew_protocol::{MonitoredSite, ProducerIdentity, SitePersistencePolicy};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::watch;

use super::{
    MAX_DESCRIPTOR_BYTES, PredecessorInput, RegionalRunOptions, ResponseDesigns, RollingCarryover,
    read_bounded, run_with_options,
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
    /// Evaluate the user's saved site in each run (ADR-0117). Needs a
    /// serving daemon, which owns the site registry.
    #[serde(default)]
    pub follow_saved_site: bool,
    /// Least time from a run's start to a rotation for a changed saved site,
    /// so repeated edits cannot burst reconnects past provider limits.
    #[serde(default = "default_site_rotation_millis")]
    pub minimum_site_rotation_millis: u64,
}

const fn default_failure_backoff_millis() -> u64 {
    30_000
}

const fn default_site_rotation_millis() -> u64 {
    60_000
}

const MIN_SITE_ROTATION_MILLIS: u64 = 1_000;
const MAX_SITE_ROTATION_MILLIS: u64 = 3_600_000;
const POLICY_FILE: &str = "observed-policy.json";

/// The saved site a run evaluates: the most recently updated active site that
/// is kept in a local file. A session-only site is never written to disk.
/// This matches the console's own fallback for "your location".
pub fn eligible_site<'a>(
    sites: impl IntoIterator<Item = &'a MonitoredSite>,
) -> Option<MonitoredSite> {
    sites
        .into_iter()
        .filter(|site| site.active && site.persistence == SitePersistencePolicy::LocalFile)
        .max_by_key(|site| site.updated_utc.unix_nanos())
        .cloned()
}

/// The base descriptor's site policy; each run replaces its site.
struct BasePolicy {
    config: Value,
    profile_id: String,
}

fn base_policy(descriptor: &Value) -> Result<BasePolicy> {
    let selection = descriptor
        .get("verified_observed_policy")
        .filter(|value| !value.is_null())
        .context(
            "following the saved site needs a verified_observed_policy in the base descriptor",
        )?;
    let bytes = crate::recorded_regional::read_track_configuration(
        Path::new(selection["path"].as_str().context("site policy path")?),
        selection["sha256"]
            .as_str()
            .context("site policy SHA-256")?,
        RecordedObservedPolicy::MAX_CONFIG_BYTES,
        "site policy",
    )?;
    let config: Value = serde_json::from_slice(&bytes).context("site policy configuration")?;
    let profile_id = config["policy"]["profiles"][0]["policy_id"]
        .as_str()
        .context("site policy needs one observed profile")?
        .to_owned();
    Ok(BasePolicy { config, profile_id })
}

/// Sets the run's site policy in `descriptor` and returns what the ledger
/// records about it. With no usable site the run has no site policy.
fn pin_site(
    descriptor: &mut Value,
    folder: &Path,
    policy: &BasePolicy,
    site: Option<&MonitoredSite>,
) -> Result<Value> {
    let usable = site.filter(|site| {
        site.local_decision_profile_id
            .as_ref()
            .is_none_or(|id| id.as_str() == policy.profile_id)
    });
    let Some(site) = usable else {
        let object = descriptor
            .as_object_mut()
            .context("rolling descriptor must be an object")?;
        object.remove("verified_observed_policy");
        object.remove("verified_observed_policy_publication_epochs");
        return Ok(json!({"site": if site.is_some() { "profile_differs" } else { "none" }}));
    };
    let mut config = policy.config.clone();
    config["site"] = serde_json::to_value(site)?;
    let bytes = serde_json::to_vec_pretty(&config)?;
    ensure!(
        bytes.len() <= RecordedObservedPolicy::MAX_CONFIG_BYTES,
        "the run's site policy exceeds its byte limit"
    );
    let path = folder.join(POLICY_FILE);
    fs::write(&path, &bytes)?;
    let digest = sha256(&bytes);
    descriptor["verified_observed_policy"]["path"] = json!(path);
    descriptor["verified_observed_policy"]["sha256"] = json!(digest);
    Ok(
        json!({"site":"saved","site_id":site.site_id,"revision":site.revision,
        "policy_sha256":digest}),
    )
}

/// Whether the saved site differs from the one a run pinned.
fn site_changed(pinned: Option<&MonitoredSite>, now: Option<&MonitoredSite>) -> bool {
    pinned.map(|site| (&site.site_id, site.revision))
        != now.map(|site| (&site.site_id, site.revision))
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
        ensure!(
            (MIN_SITE_ROTATION_MILLIS..=MAX_SITE_ROTATION_MILLIS)
                .contains(&self.minimum_site_rotation_millis),
            "rolling site rotation must wait between one second and one hour"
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

/// One written successor: its descriptor and digest, its primary run
/// directory, and what it pinned for the saved site, if it follows one.
struct Successor {
    descriptor: PathBuf,
    descriptor_sha256: String,
    primary: PathBuf,
    site_policy: Option<Value>,
}

/// Writes the successor's profiles, site policy and descriptor inside its
/// own run folder.
fn write_successor(
    base: &Value,
    profiles: &[BaseProfile],
    root: &Path,
    sequence: u64,
    site: Option<(&BasePolicy, Option<&MonitoredSite>)>,
) -> Result<Successor> {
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
    let site_policy = site
        .map(|(policy, site)| pin_site(&mut descriptor, &folder, policy, site))
        .transpose()?;
    let bytes = serde_json::to_vec_pretty(&descriptor)?;
    let path = folder.join("descriptor.json");
    fs::write(&path, &bytes)?;
    Ok(Successor {
        descriptor: path,
        descriptor_sha256: sha256(&bytes),
        primary: primary.context("rolling descriptor has no profiles")?,
        site_policy,
    })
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
fn resume(ledger: &Ledger, base_sha256: &str) -> Result<(u64, Option<PredecessorInput>, bool)> {
    let rows = ledger.rows()?;
    let Some((row, last)) = rows
        .iter()
        .enumerate()
        .rev()
        .find(|(_, row)| row["sequence"].is_u64())
    else {
        return Ok((0, None, false));
    };
    let sequence = last["sequence"].as_u64().context("rolling sequence")?;
    let next = sequence
        .checked_add(1)
        .context("rolling sequence overflow")?;
    let base_changed = rows[..row]
        .iter()
        .rev()
        .find(|row| row["event"] == "supervisor_started")
        .and_then(|row| row["base_descriptor_sha256"].as_str())
        .is_some_and(|previous| previous != base_sha256);
    if last["event"] != "run_finished" || last["status"] != "stopped" {
        // An interrupted or failed run is never pinned; the successor starts cold.
        return Ok((next, None, base_changed));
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
    // A new preparation can change even an otherwise identical station
    // response's receipt provenance. The predecessor requires exact pins.
    let predecessor = (!base_changed).then_some(PredecessorInput {
        result,
        sha256: expected,
    });
    Ok((next, predecessor, base_changed))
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
    run_rolling_with(
        base,
        shutdown,
        options,
        rolling,
        None,
        |path, run_options, stop| {
            let (producer, clock) = (producer.clone(), clock.clone());
            async move {
                run_with_options(&path, context, producer, clock, stop, run_options).await
            }
        },
    )
    .await
}

/// Waits for the next saved-site change; never resolves without a source.
async fn next_site_change(saved_site: &mut Option<watch::Receiver<Option<MonitoredSite>>>) {
    if let Some(receiver) = saved_site
        && receiver.changed().await.is_ok()
    {
        return;
    }
    // No source, or its sender is gone: the pinned site stays.
    std::future::pending::<()>().await;
}

/// The rolling supervisor with the caller running each run, for example a
/// serving daemon that attaches each run's views to its console. Each run
/// gets its own stop signal: the supervisor's shutdown, or a saved-site
/// rotation from `saved_site` when the configuration follows it.
pub async fn run_rolling_with<F, Fut>(
    base: &Path,
    mut shutdown: watch::Receiver<bool>,
    options: RollingRunOptions,
    rolling: &RollingConfig,
    mut saved_site: Option<watch::Receiver<Option<MonitoredSite>>>,
    mut run: F,
) -> Result<Value>
where
    F: FnMut(PathBuf, RegionalRunOptions, watch::Receiver<bool>) -> Fut,
    Fut: std::future::Future<Output = Result<Value>>,
{
    rolling.validate()?;
    ensure!(
        rolling.follow_saved_site == saved_site.is_some(),
        "following the saved site needs a serving daemon with a site registry"
    );
    let base_bytes = read_bounded(base, MAX_DESCRIPTOR_BYTES)?;
    let descriptor: Value = serde_json::from_slice(&base_bytes)?;
    let profiles = base_profiles(&descriptor, &rolling.public_source_terms)?;
    let policy = rolling
        .follow_saved_site
        .then(|| base_policy(&descriptor))
        .transpose()?;
    let rotation = Duration::from_millis(rolling.minimum_site_rotation_millis);
    fs::create_dir_all(rolling.root.join(RUNS))?;
    let ledger = Ledger {
        path: rolling.root.join(LEDGER_FILE),
    };
    let base_sha256 = sha256(&base_bytes);
    let (mut sequence, mut predecessor, base_changed) = resume(&ledger, &base_sha256)?;
    if !options.working_retirement {
        // Without native working state every run starts cold by design.
        predecessor = None;
    }
    ledger.append(json!({"event":"supervisor_started","base_descriptor":base,
        "base_descriptor_sha256":base_sha256,"first_sequence":sequence,
        "base_descriptor_changed":base_changed,"public_source_terms":rolling.public_source_terms,"retained_runs":rolling.retained_runs,
        "working_state":options.working_retirement,"continuation":"local_public_terms"}))?;
    let mut runs = 0_u64;
    let mut stop_reason = "shutdown";
    let response_designs = ResponseDesigns::default();
    let rolling_carryover = RollingCarryover::enabled();
    loop {
        if *shutdown.borrow() {
            rolling_carryover.clear();
            break;
        }
        if rolling.maximum_runs.is_some_and(|limit| runs >= limit) {
            stop_reason = "maximum_runs";
            rolling_carryover.clear();
            break;
        }
        let pinned = saved_site
            .as_mut()
            .and_then(|receiver| receiver.borrow_and_update().clone());
        let successor = write_successor(
            &descriptor,
            &profiles,
            &rolling.root,
            sequence,
            policy.as_ref().map(|policy| (policy, pinned.as_ref())),
        )?;
        let primary = successor.primary;
        ledger.append(json!({"event":"run_started","sequence":sequence,
            "descriptor":successor.descriptor,"descriptor_sha256":successor.descriptor_sha256,
            "site_policy":successor.site_policy,
            "predecessor":predecessor.as_ref().map(|p| json!({"result":p.result,"sha256":p.sha256}))}))?;
        let (stop_run, run_stop) = watch::channel(*shutdown.borrow());
        let started = tokio::time::Instant::now();
        let running = run(
            successor.descriptor,
            RegionalRunOptions {
                working_retirement: options.working_retirement,
                predecessor: predecessor.clone(),
                checkpoint: options.checkpoint,
                shadow_dsp: options.shadow_dsp,
                station_motion: options.station_motion,
                journal_segment_bytes: options.journal_segment_bytes,
                response_designs: response_designs.clone(),
                rolling_carryover: rolling_carryover.clone(),
            },
            run_stop,
        );
        tokio::pin!(running);
        let mut rotation_due = None;
        let mut stopping = false;
        let outcome = loop {
            tokio::select! {
                outcome = &mut running => break outcome,
                changed = shutdown.changed(), if !stopping => {
                    if changed.is_err() || *shutdown.borrow() {
                        stopping = true;
                        stop_run.send_replace(true);
                    }
                }
                () = next_site_change(&mut saved_site), if !stopping => {
                    let now = saved_site.as_ref().and_then(|receiver| receiver.borrow().clone());
                    rotation_due = site_changed(pinned.as_ref(), now.as_ref())
                        .then(|| (started + rotation).max(tokio::time::Instant::now()));
                }
                () = tokio::time::sleep_until(rotation_due.unwrap_or_else(tokio::time::Instant::now)),
                    if rotation_due.is_some() && !stopping =>
                {
                    rotation_due = None;
                    let now = saved_site.as_ref().and_then(|receiver| receiver.borrow().clone());
                    if site_changed(pinned.as_ref(), now.as_ref()) {
                        ledger.append(json!({"event":"site_rotation","sequence":sequence,
                            "site_id":now.as_ref().map(|site| &site.site_id),
                            "revision":now.as_ref().map(|site| site.revision)}))?;
                        stopping = true;
                        stop_run.send_replace(true);
                    }
                }
            }
        };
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
            rolling_carryover.clear();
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
    rolling_carryover.clear();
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
    use super::{
        Ledger, RollingConfig, RollingRunOptions, base_policy, eligible_site, pin_site, resume,
        run_rolling_with, sha256,
    };
    use eew_protocol::MonitoredSite;
    use serde_json::{Value, json};
    use std::{
        path::{Path, PathBuf},
        sync::{Arc, Mutex},
    };

    fn config(root: &std::path::Path) -> RollingConfig {
        RollingConfig {
            root: root.to_path_buf(),
            public_source_terms: vec!["public-terms".to_owned()],
            retained_runs: 2,
            failure_backoff_millis: 0,
            maximum_runs: None,
            follow_saved_site: false,
            minimum_site_rotation_millis: 60_000,
        }
    }

    fn site(
        id: &str,
        revision: u64,
        persistence: &str,
        active: bool,
        updated: &str,
    ) -> MonitoredSite {
        serde_json::from_value(json!({
            "schema_version": eew_protocol::MONITORED_SITE_STATE_SCHEMA, "site_id": id,
            "revision": revision, "label": "Test place", "latitude_degrees": 34.0,
            "longitude_degrees": -118.0, "horizontal_uncertainty_metres": 0.0,
            "location_source": "manual", "acquired_utc": "2017-01-01T00:00:00Z",
            "persistence": persistence, "privacy": "private_local_exact", "active": active,
            "created_utc": "2017-01-01T00:00:00Z", "updated_utc": updated}))
        .expect("authored site")
    }

    /// A base descriptor with one public profile and an observed site policy.
    fn base(root: &Path) -> anyhow::Result<PathBuf> {
        let data = root.join("data").to_string_lossy().replace('\\', "/");
        let profile = format!(
            "[capture]\ndata_directory = {{ kind = \"absolute\", path = \"{data}\" }}\n\
             [capture.integration]\nsource_terms_id = \"public-terms\"\n"
        );
        let profile_path = root.join("profile.toml");
        std::fs::write(&profile_path, &profile)?;
        let policy = serde_json::to_vec(&json!({
            "site": site("authored.base", 1, "session_only", true, "2017-01-01T00:00:00Z"),
            "policy": {"profiles": [{"policy_id": "test.peak"}]},
            "evidence_class": "component_only"}))?;
        let policy_path = root.join("policy.json");
        std::fs::write(&policy_path, &policy)?;
        let descriptor = root.join("base.json");
        std::fs::write(
            &descriptor,
            serde_json::to_vec(&json!({
                "connections": [{"id": "c1", "profiles": [
                    {"path": profile_path, "sha256": sha256(profile.as_bytes())}]}],
                "verified_observed_policy": {"path": policy_path, "sha256": sha256(&policy),
                    "authority": "authored.test"},
                "verified_observed_policy_publication_epochs": {"maximum_epochs": 4}}))?,
        )?;
        Ok(descriptor)
    }

    #[test]
    fn the_saved_site_is_the_latest_active_one_kept_in_a_local_file() {
        let sites = [
            site(
                "site.local.1",
                1,
                "local_file",
                true,
                "2017-01-02T00:00:00Z",
            ),
            site(
                "site.session.2",
                1,
                "session_only",
                true,
                "2017-01-03T00:00:00Z",
            ),
            site(
                "site.local.3",
                1,
                "local_file",
                false,
                "2017-01-04T00:00:00Z",
            ),
            site(
                "site.local.4",
                1,
                "local_file",
                true,
                "2017-01-01T00:00:00Z",
            ),
        ];
        let chosen = eligible_site(&sites).expect("a saved site");
        assert_eq!(chosen.site_id.as_str(), "site.local.1");
        assert!(eligible_site(&sites[1..3]).is_none());
    }

    #[test]
    fn a_run_pins_the_saved_site_and_drops_the_policy_without_one() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let base: Value = serde_json::from_slice(&std::fs::read(base(root.path())?)?)?;
        let policy = base_policy(&base)?;
        let saved = site(
            "site.local.7",
            3,
            "local_file",
            true,
            "2017-01-02T00:00:00Z",
        );

        let mut descriptor = base.clone();
        let summary = pin_site(&mut descriptor, root.path(), &policy, Some(&saved))?;
        let path = descriptor["verified_observed_policy"]["path"]
            .as_str()
            .expect("pinned path");
        let bytes = std::fs::read(path)?;
        assert_eq!(
            descriptor["verified_observed_policy"]["sha256"],
            json!(sha256(&bytes))
        );
        let written: Value = serde_json::from_slice(&bytes)?;
        assert_eq!(written["site"], serde_json::to_value(&saved)?);
        assert_eq!(
            written["policy"],
            base["verified_observed_policy"]["path"]
                .as_str()
                .map(|path| -> anyhow::Result<Value> {
                    Ok(serde_json::from_slice::<Value>(&std::fs::read(path)?)?["policy"].clone())
                })
                .expect("base policy path")?
        );
        assert_eq!(
            descriptor["verified_observed_policy"]["authority"],
            "authored.test"
        );
        // The ledger never carries coordinates.
        assert_eq!(summary["revision"], 3);
        assert!(!summary.to_string().contains("latitude"));

        for (site, reason) in [
            (None, "none"),
            (
                Some(MonitoredSite {
                    local_decision_profile_id: Some(eew_protocol::OpaqueId::new(
                        "profile", "other",
                    )?),
                    ..saved.clone()
                }),
                "profile_differs",
            ),
        ] {
            let mut descriptor = base.clone();
            let summary = pin_site(&mut descriptor, root.path(), &policy, site.as_ref())?;
            assert_eq!(summary["site"], reason);
            assert!(descriptor.get("verified_observed_policy").is_none());
            assert!(
                descriptor
                    .get("verified_observed_policy_publication_epochs")
                    .is_none()
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn a_changed_saved_site_rotates_the_run_after_its_minimum() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let base = base(root.path())?;
        let mut rolling = config(&root.path().join("rolling"));
        rolling.follow_saved_site = true;
        rolling.minimum_site_rotation_millis = 1_000;
        rolling.maximum_runs = Some(2);

        // Following needs a site source.
        let (_quiet, shutdown) = tokio::sync::watch::channel(false);
        let refused = run_rolling_with(
            &base,
            shutdown.clone(),
            RollingRunOptions::default(),
            &rolling,
            None,
            |_, _, _| async { Ok(json!({"status": "stopped"})) },
        )
        .await;
        assert!(refused.is_err());

        let first = site(
            "site.local.1",
            1,
            "local_file",
            true,
            "2017-01-02T00:00:00Z",
        );
        let (sites, saved) = tokio::sync::watch::channel(Some(first.clone()));
        let stops = Arc::new(Mutex::new(Vec::new()));
        let started = tokio::time::Instant::now();
        let supervisor = run_rolling_with(
            &base,
            shutdown,
            RollingRunOptions {
                working_retirement: true,
                ..RollingRunOptions::default()
            },
            &rolling,
            Some(saved),
            |descriptor, _, mut stop| {
                let stops = stops.clone();
                async move {
                    let folder = descriptor.parent().expect("run folder").to_path_buf();
                    std::fs::create_dir_all(folder.join("c1").join("data"))?;
                    // The first run lasts until it is told to stop.
                    if folder.ends_with("000000") {
                        while !*stop.borrow() {
                            stop.changed().await?;
                        }
                        stops.lock().expect("stops").push(started.elapsed());
                    }
                    Ok(json!({"status": "stopped"}))
                }
            },
        );
        let edit = async {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            sites.send_replace(Some(MonitoredSite {
                revision: eew_protocol::Revision::new(2).expect("revision"),
                ..first.clone()
            }));
        };
        let (report, ()) = tokio::join!(supervisor, edit);
        assert_eq!(report?["runs"], 2);
        // The rotation waited for the minimum after the run started.
        let stopped = stops.lock().expect("stops")[0];
        assert!(
            stopped >= std::time::Duration::from_millis(1_000),
            "{stopped:?}"
        );

        let rows: Vec<Value> = std::fs::read_to_string(rolling.root.join(super::LEDGER_FILE))?
            .lines()
            .map(serde_json::from_str)
            .collect::<Result<_, _>>()?;
        let pinned = rows
            .iter()
            .filter(|row| row["event"] == "run_started")
            .map(|row| row["site_policy"]["revision"].clone())
            .collect::<Vec<_>>();
        assert_eq!(pinned, [json!(1), json!(2)]);
        assert!(
            rows.iter()
                .any(|row| row["event"] == "site_rotation" && row["revision"] == 2)
        );
        Ok(())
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
        let mut eager = config(root.path());
        eager.minimum_site_rotation_millis = 999;
        let mut sluggish = config(root.path());
        sluggish.minimum_site_rotation_millis = 3_600_001;
        for refused in [one, empty, relative, zero, slow, eager, sluggish] {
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
        assert_eq!(resume(&ledger, "old-base")?.0, 0);

        let result = root.path().join("rolling-result.json");
        std::fs::write(&result, b"{\"status\":\"stopped\"}")?;
        let digest = sha256(b"{\"status\":\"stopped\"}");
        ledger.append(json!({"event":"supervisor_started","base_descriptor_sha256":"old-base"}))?;
        ledger.append(json!({"event":"run_started","sequence":4}))?;
        ledger.append(
            json!({"event":"run_finished","sequence":4,"status":"stopped",
            "result":result,"result_sha256":digest}),
        )?;
        let (next, predecessor, _) = resume(&ledger, "old-base")?;
        assert_eq!(next, 5);
        assert_eq!(predecessor.map(|p| p.sha256), Some(digest.clone()));
        let (next, predecessor, base_changed) = resume(&ledger, "fresh-base")?;
        assert_eq!(next, 5);
        assert!(predecessor.is_none() && base_changed);

        // A run that started but never finished is never pinned.
        ledger.append(json!({"event":"run_started","sequence":5}))?;
        let (next, predecessor, _) = resume(&ledger, "old-base")?;
        assert_eq!(next, 6);
        assert!(predecessor.is_none());

        // A failed run is never pinned either.
        ledger.append(
            json!({"event":"run_finished","sequence":6,"status":"failed",
            "result":result,"result_sha256":digest}),
        )?;
        assert!(resume(&ledger, "old-base")?.1.is_none());

        // A pinned result that changed on disk stops the restart.
        ledger.append(
            json!({"event":"run_finished","sequence":7,"status":"stopped",
            "result":result,"result_sha256":digest}),
        )?;
        std::fs::write(&result, b"{\"status\":\"changed\"}")?;
        assert!(resume(&ledger, "old-base").is_err());
        Ok(())
    }
}
