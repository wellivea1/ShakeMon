//! The exact site and policy a user explicitly remembers for Personal Watch.

use crate::{
    client::BackendView,
    projection::Projected,
    setup::{load_preference, save_preference},
};
use eew_protocol::{BackendMode, OpaqueId, Revision, Sha256Hex};
use serde::{Deserialize, Serialize};
use std::{fs, io, path::PathBuf};

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Target {
    registry: Sha256Hex,
    pub(super) site: OpaqueId,
    revision: Revision,
    snapshot: Sha256Hex,
    profile: OpaqueId,
    policy: Sha256Hex,
}

impl Target {
    /// Use only the ordinary local policy projection, never a recorded
    /// decision, a display test, or a selected site without a bound policy.
    pub(super) fn current(projected: &Projected, backend: &BackendView) -> Option<Self> {
        if !backend.connection.is_current()
            || backend.mode != Some(BackendMode::LiveShadow)
            || backend.service_instance_id.is_none()
            || backend.stream_epoch.is_none()
            || backend.site_registry_recovery_required()
        {
            return None;
        }
        let (view, registry) = projected.current_watch_policy()?;
        let site = &projected.site(&view.site_id)?.payload;
        if !view.matches_site(site) {
            return None;
        }
        Some(Self {
            registry,
            site: site.site_id.clone(),
            revision: site.revision,
            snapshot: Sha256Hex::from_content_hash(view.site_snapshot_sha256),
            profile: OpaqueId::new("profile", &view.profile_id).ok()?,
            policy: Sha256Hex::from_content_hash(view.policy_sha256),
        })
    }
}

#[derive(Default)]
pub(super) struct Preference {
    path: Option<PathBuf>,
    pub(super) saved: Option<Target>,
    pub(super) error: Option<&'static str>,
}

impl Preference {
    pub(super) fn load(path: Option<PathBuf>) -> Self {
        let Some(path) = path else {
            return Self::default();
        };
        let (saved, error) = match load_preference(&path) {
            Ok(saved) => (Some(saved), None),
            Err(error) if error.kind() == io::ErrorKind::NotFound => (None, None),
            Err(_) => (
                None,
                Some("ShakeMon could not read the saved alert location."),
            ),
        };
        Self {
            path: Some(path),
            saved,
            error,
        }
    }

    pub(super) const fn enabled(&self) -> bool {
        self.path.is_some()
    }

    pub(super) fn remember(&mut self, target: Target) {
        if let Some(path) = &self.path {
            if save_preference(path, &target).is_ok() {
                self.saved = Some(target);
                self.error = None;
            } else {
                self.error = Some("ShakeMon could not save the alert location.");
            }
        }
    }

    pub(super) fn forget(&mut self) {
        if let Some(path) = &self.path {
            let removed = fs::remove_file(path);
            if removed.is_ok()
                || removed.is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
            {
                self.saved = None;
                self.error = None;
            } else {
                self.error = Some("ShakeMon could not remove the saved alert location.");
            }
        }
    }
}
