//! Finite, separately pinned capture grants supervised by one station host.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    net::IpAddr,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use eew_capture::{CaptureStorage, FilesystemCaptureStorage};
use eew_core::{
    Clock, ClockReading, ConfigValidationContext, DEVELOPMENT_CAPTURE_DRAIN_TIMEOUT,
    DevelopmentSeedLinkFormat, MAX_CONFIGURATION_BYTES, ValidatedConfig, ValidatedSeedLinkProvider,
    find_repository_root,
};
use eew_protocol::{
    Sha256Hex,
    signed::capture_grant::{MAX_AUTHORIZATION_BYTES, PublicKey},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{sync::oneshot, time::Instant};

use super::{
    Authority, AuthorityClock, Journal, MAX_PROFILES, PreparedConnection, Profile, StationMessage,
    StationRoute, checkpoint, hash, persist, raw_epochs, read_bounded, run_connection,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Successor {
    #[serde(default)]
    profiles: Vec<Profile>,
    #[serde(default)]
    pub(super) deferred: Option<DeferredRegistration>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DeferredRegistration {
    run_directory: PathBuf,
    wait_millis: u64,
    max_records: usize,
    stop_free_bytes: u64,
    #[serde(default)]
    authorization: Option<RegisteredAuthorization>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RegisteredAuthorization {
    path: PathBuf,
    public_key_hex: String,
    profile_count: usize,
}

const RETAINED_AUTHORIZATION: &str = "capture-grant-authorization.json";
pub(super) const AUTHORIZATION_SHA256: &str = "capture_grant_authorization_sha256";

pub(super) fn admission_digest(event: &Value) -> Result<Option<Sha256Hex>> {
    if event["record_type"] != "capture_successor_admitted" {
        return Ok(None);
    }
    event
        .get(AUTHORIZATION_SHA256)
        .map(|digest| {
            serde_json::from_value(digest.clone()).context("capture grant admission SHA-256")
        })
        .transpose()
}

struct GrantScope {
    descriptor_sha256: String,
    connection: String,
    ordinal: usize,
}

impl RegisteredAuthorization {
    fn verify(&self, bytes: &[u8], scope: &GrantScope) -> Result<Vec<Profile>> {
        let authorization = PublicKey::from_hex(&self.public_key_hex)?
            .verify(bytes)
            .context("signed capture grant authorization verification failed")?;
        ensure!(
            authorization.descriptor_sha256
                == eew_protocol::Sha256Hex::parse(&scope.descriptor_sha256)
                    .map_err(anyhow::Error::msg)?
                && authorization.connection == scope.connection
                && authorization.ordinal == scope.ordinal
                && authorization.profiles.len() == self.profile_count,
            "signed capture grant authorization differs from the registered slot"
        );
        Ok(authorization.profiles)
    }
}

impl Successor {
    fn authorization(&self) -> Option<&RegisteredAuthorization> {
        self.deferred.as_ref()?.authorization.as_ref()
    }

    pub(super) fn profile_count(&self) -> Result<usize> {
        if let Some(authorization) = self.authorization() {
            ensure!(
                self.profiles.is_empty() && authorization.path.is_absolute(),
                "signed capture grant requires an absolute authorization path and no static profile pins"
            );
            PublicKey::from_hex(&authorization.public_key_hex)?;
            Ok(authorization.profile_count)
        } else {
            Ok(self.profiles.len())
        }
    }

    pub(super) fn retained_pins(
        &self,
        root: &Path,
        descriptor_sha256: &str,
        connection: &str,
        ordinal: usize,
    ) -> Result<(Vec<Profile>, Option<String>)> {
        let Some(authorization) = self.authorization() else {
            return Ok((self.profiles.clone(), None));
        };
        let bytes = read_bounded(&root.join(RETAINED_AUTHORIZATION), MAX_AUTHORIZATION_BYTES)?;
        let profiles = authorization.verify(
            &bytes,
            &GrantScope {
                descriptor_sha256: descriptor_sha256.to_owned(),
                connection: connection.to_owned(),
                ordinal,
            },
        )?;
        Ok((profiles, Some(hash(&bytes))))
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct StorageRegistration {
    pub(super) run_directory: PathBuf,
    pub(super) max_records: usize,
    pub(super) stop_free_bytes: u64,
}

impl StorageRegistration {
    pub(super) fn from_config(config: &ValidatedConfig) -> Result<Self> {
        let policy = config
            .capture_run_policy()
            .context("regional capture policy")?;
        Ok(Self {
            run_directory: config
                .development_capture()
                .context("regional capture root")?
                .run_directory()
                .to_path_buf(),
            max_records: usize::try_from(policy.max_records())?,
            stop_free_bytes: policy.stop_free_bytes(),
        })
    }
}

impl DeferredRegistration {
    fn storage(&self) -> StorageRegistration {
        StorageRegistration {
            run_directory: self.run_directory.clone(),
            max_records: self.max_records,
            stop_free_bytes: self.stop_free_bytes,
        }
    }

    pub(super) fn verify(&self, config: &ValidatedConfig) -> Result<()> {
        ensure!(
            self.storage() == StorageRegistration::from_config(config)?,
            "deferred capture grant root or storage policy differs from its registration"
        );
        Ok(())
    }
}

pub(super) enum SuccessorPlan {
    Ready(Box<Validated>),
    Deferred(Deferred),
}

pub(super) struct Deferred {
    registration: DeferredRegistration,
    resolved_root: PathBuf,
    profiles: Arc<[Profile]>,
}

impl SuccessorPlan {
    pub(super) fn prepare(
        successor: &Successor,
        original: &Validated,
        format: DevelopmentSeedLinkFormat,
        selection: StorageSelection,
        context: &ConfigValidationContext,
        run_roots: &mut BTreeSet<PathBuf>,
        total_profiles: &mut usize,
    ) -> Result<Self> {
        if let Some(registration) = &successor.deferred {
            count_profiles(successor.profile_count()?, total_profiles)?;
            for profile in &successor.profiles {
                ensure!(
                    profile.path.is_absolute(),
                    "original profile path must be absolute"
                );
                eew_protocol::Sha256Hex::parse(&profile.sha256).map_err(anyhow::Error::msg)?;
            }
            ensure!(
                (1..=60_000).contains(&registration.wait_millis) && registration.max_records > 0,
                "deferred capture grant requires a positive record bound and a wait of at most 60 seconds"
            );
            if let Some(layout) = selection.raw_epochs {
                layout.validate(u64::try_from(registration.max_records)?)?;
            }
            let resolved_root = register_root(&registration.run_directory, run_roots, true)?;
            return Ok(Self::Deferred(Deferred {
                registration: registration.clone(),
                resolved_root,
                profiles: Arc::from(successor.profiles.clone()),
            }));
        }
        let next = Validated::load(
            format,
            selection,
            context,
            &successor.profiles,
            run_roots,
            total_profiles,
            true,
        )?;
        original.verify_successor(&next)?;
        Ok(Self::Ready(Box::new(next)))
    }

    pub(super) fn storage(&self) -> Result<StorageRegistration> {
        match self {
            Self::Ready(grant) => StorageRegistration::from_config(&grant.configs[0]),
            Self::Deferred(grant) => Ok(grant.registration.storage()),
        }
    }
}

impl Deferred {
    async fn admit(
        self,
        format: DevelopmentSeedLinkFormat,
        selection: StorageSelection,
        context: ConfigValidationContext,
        original: (&ValidatedSeedLinkProvider, &ValidatedConfig),
        authority: &Authority,
        scope: GrantScope,
    ) -> Result<Validated> {
        let mut stop = authority.stop.subscribe();
        let deadline = Instant::now() + Duration::from_millis(self.registration.wait_millis);
        let scope = Arc::new(scope);
        let read = async {
            loop {
                let declared_profiles = self.profiles.clone();
                let authorization = self.registration.authorization.clone();
                let scope = scope.clone();
                let context = context.clone();
                let probe = super::spawn_owned_io(
                    "regional successor validation",
                    move || -> Result<Option<Validated>> {
                        let (profiles, authorization_bytes) = match authorization {
                            Some(registration) => {
                                if !regular_file_exists(&registration.path)? {
                                    return Ok(None);
                                }
                                let bytes =
                                    read_bounded(&registration.path, MAX_AUTHORIZATION_BYTES)?;
                                (Arc::from(registration.verify(&bytes, &scope)?), Some(bytes))
                            }
                            None => (declared_profiles, None),
                        };
                        for profile in profiles.iter() {
                            if !regular_file_exists(&profile.path)? {
                                return Ok(None);
                            }
                        }
                        let mut roots = BTreeSet::new();
                        let mut profile_count = 0;
                        let mut grant = Validated::load(
                            format,
                            selection,
                            &context,
                            &profiles,
                            &mut roots,
                            &mut profile_count,
                            true,
                        )?;
                        grant.authorization = authorization_bytes;
                        Ok(Some(grant))
                    },
                )?;
                if let Some(grant) = probe
                    .await
                    .context("deferred capture validation outcome unknown")??
                {
                    ensure!(
                        Instant::now() < deadline,
                        "deferred capture admission deadline expired"
                    );
                    self.registration.verify(&grant.configs[0])?;
                    ensure!(
                        grant.resolved_root == self.resolved_root,
                        "deferred capture grant parent changed after preflight"
                    );
                    verify_successor_registration(
                        original.0,
                        original.1,
                        &grant.profile,
                        &grant.configs[0],
                    )?;
                    return Ok(grant);
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        };
        tokio::select! {
            biased;
            _ = stop.wait_for(|stopping| *stopping) => anyhow::bail!("stopping during deferred capture admission"),
            result = tokio::time::timeout_at(deadline, read) => {
                result.context("deferred capture admission deadline expired")?
            }
        }
    }
}

pub(super) struct Validated {
    pub(super) configs: Vec<ValidatedConfig>,
    pub(super) profile: ValidatedSeedLinkProvider,
    originals: Vec<Vec<u8>>,
    resolved_root: PathBuf,
    authorization: Option<Vec<u8>>,
}

#[derive(Clone, Copy)]
pub(super) struct StorageSelection {
    pub(super) buffered: bool,
    pub(super) raw_epochs: Option<raw_epochs::Layout>,
}

#[derive(Clone, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Identity {
    pub(super) ordinal: usize,
    pub(super) run_directory: PathBuf,
}

impl Validated {
    pub(super) fn load(
        format: DevelopmentSeedLinkFormat,
        selection: StorageSelection,
        context: &ConfigValidationContext,
        profiles: &[Profile],
        run_roots: &mut BTreeSet<PathBuf>,
        total_profiles: &mut usize,
        loopback_plan: bool,
    ) -> Result<Self> {
        count_profiles(profiles.len(), total_profiles)?;
        let mut configs = Vec::with_capacity(profiles.len());
        let mut originals = Vec::with_capacity(profiles.len());
        for profile in profiles {
            ensure!(
                profile.path.is_absolute(),
                "original profile path must be absolute"
            );
            let bytes = read_bounded(&profile.path, MAX_CONFIGURATION_BYTES)?;
            ensure!(
                hash(&bytes) == profile.sha256,
                "original profile SHA-256 mismatch"
            );
            let station = ValidatedConfig::from_regional_station_profile(&bytes, context)?;
            ensure!(
                !station.live_stationxml().is_enabled(),
                "regional pinned-metadata mode does not execute per-station metadata refresh"
            );
            configs.push(station);
            originals.push(bytes);
        }
        let profile = ValidatedSeedLinkProvider::multiplexed_development(&configs, format)?;
        let first = &configs[0];
        if let Some(layout) = selection.raw_epochs {
            layout.validate(
                first
                    .capture_run_policy()
                    .context("regional capture policy")?
                    .max_records(),
            )?;
        }
        ensure!(
            !selection.buffered || first.channel_capacity() >= 2,
            "verified capture read-ahead requires at least two configured capture slots per connection"
        );
        let run = first
            .development_capture()
            .context("regional development profile")?
            .run_directory();
        if loopback_plan {
            ensure!(
                profile
                    .session()
                    .endpoint()
                    .host()
                    .parse::<IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback()),
                "regional capture successors require loopback endpoints"
            );
        }
        let resolved = register_root(run, run_roots, loopback_plan)?;
        Ok(Self {
            configs,
            profile,
            originals,
            resolved_root: resolved,
            authorization: None,
        })
    }

    pub(super) fn verify_successor(&self, next: &Self) -> Result<()> {
        verify_successor_registration(
            &self.profile,
            &self.configs[0],
            &next.profile,
            &next.configs[0],
        )
    }

    pub(super) fn reserve(
        self,
        descriptor: &[u8],
        selection: StorageSelection,
        authority: &Arc<Authority>,
        mut start: Value,
        ordinal: Option<usize>,
        primary_checkpoint_owner: bool,
    ) -> Result<PreparedConnection> {
        let run = self.configs[0]
            .development_capture()
            .context("regional development profile")?
            .run_directory();
        if ordinal.is_some() {
            ensure!(
                Some(fs::canonicalize(run.parent().context("regional run parent")?)?.as_path())
                    == self.resolved_root.parent(),
                "regional capture grant run parent changed after preflight"
            );
        }
        let grant = ordinal.map(|ordinal| Identity {
            ordinal,
            run_directory: run.to_path_buf(),
        });
        let id = start["connection"]
            .as_str()
            .context("regional connection identity")?
            .to_owned();
        fs::create_dir(run)?;
        if primary_checkpoint_owner {
            let lease = checkpoint::acquire_owner(run, true)?;
            authority
                .leases
                .lock()
                .map_err(|_| anyhow::anyhow!("regional ownership poisoned"))?
                .push(lease);
        }
        let diagnostics = Arc::new(checkpoint::OwnedStorage::new(
            FilesystemCaptureStorage::open_existing(run)?,
            authority.clone(),
        ));
        diagnostics.write_immutable("regional-config.json", descriptor)?;
        for (index, bytes) in self.originals.iter().enumerate() {
            diagnostics.write_immutable(&format!("station-profile-{index}.toml"), bytes)?;
        }
        start["original_profile_sha256"] = json!(
            self.originals
                .iter()
                .map(|bytes| hash(bytes))
                .collect::<Vec<_>>()
        );
        if let Some(grant) = &grant {
            start["capture_grant"] = json!(grant);
        }
        if let Some(bytes) = &self.authorization {
            diagnostics.write_immutable(RETAINED_AUTHORIZATION, bytes)?;
            start[AUTHORIZATION_SHA256] = json!(hash(bytes));
        }
        let raw_root = self.configs[0].capture_directory();
        let storage = Arc::new(match selection.raw_epochs {
            Some(layout) => checkpoint::OwnedStorage::new(
                raw_epochs::RawEpochStorage::create(raw_root, layout)?,
                authority.clone(),
            ),
            None => checkpoint::OwnedStorage::new(
                FilesystemCaptureStorage::new(raw_root)?,
                authority.clone(),
            ),
        });
        // A retained start certifies that its raw storage was initialized.
        // No connection can open until both are ready.
        persist(diagnostics.as_ref(), "start.json", &start)?;
        Ok(PreparedConnection {
            id,
            configs: self.configs,
            verified_buffered_capture: selection.buffered,
            profile: self.profile,
            original_profiles: self.originals.len(),
            diagnostics,
            storage,
            grant,
            continuation: None,
        })
    }
}

fn count_profiles(count: usize, total: &mut usize) -> Result<()> {
    ensure!(count > 0, "regional connection has no original profiles");
    ensure!(
        count <= MAX_PROFILES - *total,
        "regional original profile capacity"
    );
    *total += count;
    Ok(())
}

fn regular_file_exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            ensure!(
                metadata.is_file(),
                "deferred capture input is not a regular file"
            );
            Ok(true)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn register_root(run: &Path, run_roots: &mut BTreeSet<PathBuf>, fresh: bool) -> Result<PathBuf> {
    ensure!(run.is_absolute(), "regional run directory must be absolute");
    let parent = fs::canonicalize(run.parent().context("regional run parent")?)?;
    ensure!(
        parent.is_dir() && find_repository_root(&parent).is_none(),
        "regional run parent must already exist outside Git"
    );
    let resolved = parent.join(run.file_name().context("regional run name")?);
    if fresh {
        ensure!(
            fs::symlink_metadata(&resolved)
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound),
            "regional capture grant requires a fresh run directory"
        );
    }
    ensure!(
        run_roots.insert(resolved.clone()),
        "regional connections share a run directory"
    );
    Ok(resolved)
}

pub(super) fn verify_successor_registration(
    profile: &ValidatedSeedLinkProvider,
    first: &ValidatedConfig,
    next_profile: &ValidatedSeedLinkProvider,
    next: &ValidatedConfig,
) -> Result<()> {
    let terms = first
        .development_capture()
        .context("regional capture terms")?;
    let next_terms = next
        .development_capture()
        .context("regional successor terms")?;
    ensure!(
        profile.provider_id() == next_profile.provider_id()
            && profile.endpoint_id() == next_profile.endpoint_id()
            && profile.session() == next_profile.session()
            && terms.source_terms_id() == next_terms.source_terms_id()
            && terms.rights_reference() == next_terms.rights_reference()
            && terms.retention_days() == next_terms.retention_days(),
        "regional successor must retain the original provider, session configuration and terms"
    );
    Ok(())
}

pub(super) struct Continuation {
    pub(super) successors: Vec<SuccessorPlan>,
    pub(super) context: ConfigValidationContext,
    pub(super) selection: StorageSelection,
    pub(super) descriptor: Arc<[u8]>,
    pub(super) start: Value,
}

pub(super) fn configured(connections: &[super::Connection]) -> bool {
    connections
        .iter()
        .any(|connection| !connection.verified_capture_successors.is_empty())
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn run(
    mut group: PreparedConnection,
    format: DevelopmentSeedLinkFormat,
    routes: BTreeMap<String, StationRoute>,
    clock: Arc<AuthorityClock>,
    journal: Journal,
    authority: Arc<Authority>,
    shadow: Option<Arc<super::shadow::Dispatch>>,
    rolling_carryover: super::RollingCarryover,
) -> Result<(Vec<Value>, bool)> {
    let Some(continuation) = group.continuation.take() else {
        let result = run_connection(
            group,
            format,
            routes,
            clock,
            journal,
            authority,
            shadow,
            rolling_carryover,
        )
        .await?;
        return Ok((vec![result], true));
    };
    let id = group.id.clone();
    let original_profile = group.profile.clone();
    let original_config = group.configs[0].clone();
    let total = continuation.successors.len() + 1;
    let mut results = Vec::with_capacity(total);
    for (previous, next) in continuation.successors.into_iter().enumerate() {
        let result = run_connection(
            group,
            format,
            routes.clone(),
            clock.clone(),
            journal.clone(),
            authority.clone(),
            None,
            super::RollingCarryover::default(),
        )
        .await?;
        let may_continue = completed_grant(&result);
        let unconfirmed = result["read_back_unconfirmed_reason"].is_string();
        results.push(result);
        let ordinal = previous + 1;
        if !may_continue || *authority.stop.borrow() {
            withheld(
                &journal,
                &id,
                ordinal,
                total,
                if unconfirmed {
                    "prior_grant_read_back_unconfirmed"
                } else {
                    "prior_grant_not_eligible_or_stopping"
                },
            );
            return Ok((results, false));
        }
        let drained =
            tokio::time::timeout(DEVELOPMENT_CAPTURE_DRAIN_TIMEOUT, drain_routes(&routes)).await;
        if !matches!(drained, Ok(Ok(()))) || *authority.stop.borrow() {
            withheld(
                &journal,
                &id,
                ordinal,
                total,
                "station_drain_unconfirmed_or_stopping",
            );
            return Ok((results, false));
        }
        let started_at = clock.now()?;
        if !journal.try_emit(
            json!({"record_type":"capture_grant_boundary", "connection":id,
            "previous_grant":previous,"successor_grant":ordinal,"observed_at":started_at,
            "sample_loss":"unknown","station_queue_drained":true}),
        ) {
            return Ok((results, false));
        }
        let fenced = tokio::time::timeout(
            DEVELOPMENT_CAPTURE_DRAIN_TIMEOUT,
            fence_routes(
                &routes,
                &id,
                &authority,
                super::grant_handoff::Cut {
                    previous,
                    next: ordinal,
                    observed_at: started_at,
                },
            ),
        )
        .await;
        if !matches!(fenced, Ok(Ok(()))) || *authority.stop.borrow() {
            withheld(
                &journal,
                &id,
                ordinal,
                total,
                "station_grant_fence_unconfirmed_or_stopping",
            );
            return Ok((results, false));
        }
        let next = match next {
            SuccessorPlan::Ready(grant) => *grant,
            SuccessorPlan::Deferred(grant) => {
                if !journal.try_emit(
                    json!({"record_type":"capture_successor_waiting", "connection":id,
                    "successor_grant":ordinal, "observed_at":started_at,
                    "wait_millis":grant.registration.wait_millis}),
                ) {
                    return Ok((results, false));
                }
                match grant
                    .admit(
                        format,
                        continuation.selection,
                        continuation.context.clone(),
                        (&original_profile, &original_config),
                        &authority,
                        GrantScope {
                            descriptor_sha256: hash(&continuation.descriptor),
                            connection: id.clone(),
                            ordinal,
                        },
                    )
                    .await
                {
                    Ok(grant) => {
                        let mut admitted = json!({
                            "record_type":"capture_successor_admitted", "connection":id,
                            "successor_grant":ordinal, "observed_at":clock.now()?,
                        });
                        if let Some(bytes) = &grant.authorization {
                            admitted[AUTHORIZATION_SHA256] = json!(hash(bytes));
                        }
                        if !journal.try_emit(admitted) {
                            return Ok((results, false));
                        }
                        grant
                    }
                    Err(error) => {
                        withheld(
                            &journal,
                            &id,
                            ordinal,
                            total,
                            &format!("successor validation: {error}"),
                        );
                        return Ok((results, false));
                    }
                }
            }
        };
        if *authority.stop.borrow() {
            withheld(&journal, &id, ordinal, total, "stopping_before_reservation");
            return Ok((results, false));
        }
        let mut start = continuation.start.clone();
        start["started_at"] = serde_json::to_value::<ClockReading>(started_at)?;
        let descriptor = continuation.descriptor.clone();
        let owner = authority.clone();
        let selection = continuation.selection;
        match super::observe_owned_io(
            "regional successor reservation",
            DEVELOPMENT_CAPTURE_DRAIN_TIMEOUT,
            move || next.reserve(&descriptor, selection, &owner, start, Some(ordinal), false),
        )
        .await
        {
            Ok(prepared) => {
                if *authority.stop.borrow() {
                    withheld(&journal, &id, ordinal, total, "stopping_after_reservation");
                    return Ok((results, false));
                }
                group = prepared;
            }
            Err(error) => {
                withheld(
                    &journal,
                    &id,
                    ordinal,
                    total,
                    &format!("successor reservation: {error}"),
                );
                return Ok((results, false));
            }
        }
    }
    let last = run_connection(
        group,
        format,
        routes,
        clock,
        journal,
        authority,
        None,
        super::RollingCarryover::default(),
    )
    .await?;
    let complete = completed_grant(&last);
    results.push(last);
    Ok((results, complete))
}

fn completed_grant(result: &Value) -> bool {
    result["failure"].is_null()
        && result["read_back_verified_records"].is_u64()
        && matches!(
            result["acquisition"]["termination"].as_str(),
            Some("registered_record_limit" | "frame_limit" | "ingress_limit" | "duration_limit")
        )
        && result["observations"]["excluded_frames"] == 0
}

async fn drain_routes(routes: &BTreeMap<String, StationRoute>) -> Result<()> {
    let mut acknowledgements = Vec::with_capacity(routes.len());
    for route in routes.values() {
        let (ack, accepted) = oneshot::channel();
        route
            .sender
            .send(StationMessage::GrantDrained(ack))
            .await
            .context("regional station closed at grant boundary")?;
        acknowledgements.push(accepted);
    }
    for accepted in acknowledgements {
        accepted
            .await
            .context("regional grant drain acknowledgement lost")?;
    }
    Ok(())
}

async fn fence_routes(
    routes: &BTreeMap<String, StationRoute>,
    connection: &str,
    authority: &Authority,
    cut: super::grant_handoff::Cut,
) -> Result<()> {
    let mut acknowledgements = Vec::new();
    for route in routes.values() {
        if !route.grant_handoff || route.continuity.selected_connection != connection {
            route
                .continuity
                .break_continuity(connection, false, authority);
            continue;
        }
        let (ack, accepted) = oneshot::channel();
        route
            .sender
            .send(StationMessage::GrantHandoff(cut, ack))
            .await
            .context("regional station closed before grant fence")?;
        acknowledgements.push(accepted);
    }
    for accepted in acknowledgements {
        accepted
            .await
            .context("regional station grant fence not acknowledged")?;
    }
    Ok(())
}

fn withheld(journal: &Journal, connection: &str, ordinal: usize, total: usize, reason: &str) {
    journal.emit(
        json!({"record_type":"capture_successors_withheld","connection":connection,
        "first_unstarted_grant":ordinal,"unstarted_grants":total-ordinal,"reason":reason}),
    );
}
