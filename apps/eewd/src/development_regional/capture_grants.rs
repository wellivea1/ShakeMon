//! Finite, separately pinned capture grants supervised by one station host.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    net::IpAddr,
    path::PathBuf,
    sync::Arc,
};

use anyhow::{Context, Result, ensure};
use eew_capture::{CaptureStorage, FilesystemCaptureStorage};
use eew_core::{
    Clock, ClockReading, ConfigValidationContext, DEVELOPMENT_CAPTURE_DRAIN_TIMEOUT,
    DevelopmentSeedLinkFormat, MAX_CONFIGURATION_BYTES, ValidatedConfig, ValidatedSeedLinkProvider,
    find_repository_root,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::{
    Authority, AuthorityClock, Journal, MAX_PROFILES, PreparedConnection, Profile, StationMessage,
    StationRoute, checkpoint, hash, persist, raw_epochs, read_bounded, run_connection,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Successor {
    pub(super) profiles: Vec<Profile>,
}

pub(super) struct Validated {
    pub(super) configs: Vec<ValidatedConfig>,
    pub(super) profile: ValidatedSeedLinkProvider,
    originals: Vec<Vec<u8>>,
    resolved_root: PathBuf,
}

#[derive(Clone, Copy)]
pub(super) struct StorageSelection {
    pub(super) buffered: bool,
    pub(super) raw_epochs: Option<raw_epochs::Layout>,
}

#[derive(Clone, Serialize)]
pub(super) struct Identity {
    ordinal: usize,
    run_directory: PathBuf,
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
        ensure!(
            !profiles.is_empty(),
            "regional connection has no original profiles"
        );
        *total_profiles += profiles.len();
        ensure!(
            *total_profiles <= MAX_PROFILES,
            "regional original profile capacity"
        );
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
        let parent = fs::canonicalize(run.parent().context("regional run parent")?)?;
        ensure!(
            parent.is_dir() && find_repository_root(&parent).is_none(),
            "regional run parent must already exist outside Git"
        );
        let resolved = parent.join(run.file_name().context("regional run name")?);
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
        Ok(Self {
            configs,
            profile,
            originals,
            resolved_root: resolved,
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
    pub(super) successors: Vec<Validated>,
    pub(super) selection: StorageSelection,
    pub(super) descriptor: Arc<[u8]>,
    pub(super) start: Value,
}

pub(super) fn configured(connections: &[super::Connection]) -> bool {
    connections
        .iter()
        .any(|connection| !connection.verified_capture_successors.is_empty())
}

pub(super) async fn run(
    mut group: PreparedConnection,
    format: DevelopmentSeedLinkFormat,
    routes: BTreeMap<String, StationRoute>,
    clock: Arc<AuthorityClock>,
    journal: Journal,
    authority: Arc<Authority>,
    shadow: Option<Arc<super::shadow::Dispatch>>,
) -> Result<(Vec<Value>, bool)> {
    let Some(continuation) = group.continuation.take() else {
        let result =
            run_connection(group, format, routes, clock, journal, authority, shadow).await?;
        return Ok((vec![result], true));
    };
    let id = group.id.clone();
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
        )
        .await?;
        let may_continue = completed_grant(&result);
        results.push(result);
        let ordinal = previous + 1;
        if !may_continue || *authority.stop.borrow() {
            withheld(
                &journal,
                &id,
                ordinal,
                total,
                "prior_grant_not_eligible_or_stopping",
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
        for route in routes.values() {
            route.break_continuity(&id, false, &authority);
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
    let last = run_connection(group, format, routes, clock, journal, authority, None).await?;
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

fn withheld(journal: &Journal, connection: &str, ordinal: usize, total: usize, reason: &str) {
    journal.emit(
        json!({"record_type":"capture_successors_withheld","connection":connection,
        "first_unstarted_grant":ordinal,"unstarted_grants":total-ordinal,"reason":reason}),
    );
}
