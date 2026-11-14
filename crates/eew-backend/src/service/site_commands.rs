//! One prepared site registry/product cut before optional disk replacement.
use super::{
    BackendError, BackendService, Command, CommandOutcome, Delta, ErrorCategory, Recoverability,
};
use crate::site::{SiteRegistry, SiteRegistryError};
use eew_protocol::{CommandResult, CommandType, MonitoredSite, SitePersistencePolicy};

/// The existing publication/reset cut is also used to preflight an asynchronous
/// write and to adopt its acknowledged result at the then-current native state.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum SiteCommit {
    None,
    Preflight,
    Persist,
    Written,
}

pub(crate) struct PendingSiteChange {
    before: SiteRegistry,
    pub(super) candidate: SiteRegistry,
    pub(super) site: MonitoredSite,
    pub(super) deletion: bool,
}

pub(crate) struct WrittenSiteChange {
    change: PendingSiteChange,
    result: Result<(), SiteRegistryError>,
}

impl PendingSiteChange {
    pub(crate) fn persist(mut self) -> WrittenSiteChange {
        let result = self.candidate.persist();
        WrittenSiteChange {
            change: self,
            result,
        }
    }
}

pub(super) const RECOVERY_QUALIFICATION: &str = "MONITORED-SITE STORAGE OUTCOME UNCERTAIN; SITE PRODUCTS ARE LAST COMMITTED STATE; RESTART AND RELOAD REGISTRY BEFORE CHANGES";

pub(super) fn mutation(kind: CommandType) -> bool {
    matches!(
        kind,
        CommandType::CreateMonitoredSite
            | CommandType::ReplaceMonitoredSite
            | CommandType::DeleteMonitoredSite
    )
}

impl BackendService {
    pub(crate) fn durable_site_command(&self, command: &Command) -> bool {
        mutation(command.command_type) && self.sites.persistence_configured()
    }

    pub(super) fn prepare_site_change(
        &mut self,
        command: &Command,
    ) -> Result<PendingSiteChange, Box<CommandOutcome>> {
        let prepared = match command.command_type {
            CommandType::CreateMonitoredSite => {
                let Some(draft) = command.arguments.create_monitored_site.clone() else {
                    return Err(Box::new(self.reject(
                        command,
                        ErrorCategory::CommandRejected,
                        "creating a monitored site requires a complete site draft",
                        Recoverability::RetrySameConnection,
                    )));
                };
                if self.reconstruction_file.is_some()
                    && draft.persistence != SitePersistencePolicy::LocalFile
                {
                    return Err(Box::new(self.reject(
                        command,
                        ErrorCategory::CommandRejected,
                        "development replay reconstruction requires persistent private sites",
                        Recoverability::RetrySameConnection,
                    )));
                }
                self.sites.prepare_create(draft, command.generated_utc)
            }
            CommandType::ReplaceMonitoredSite => {
                let Some(replacement) = command.arguments.replace_monitored_site.clone() else {
                    return Err(Box::new(self.reject(
                        command,
                        ErrorCategory::CommandRejected,
                        "replacing a monitored site requires a complete replacement",
                        Recoverability::RetrySameConnection,
                    )));
                };
                if self.reconstruction_file.is_some()
                    && replacement.replacement.persistence != SitePersistencePolicy::LocalFile
                {
                    return Err(Box::new(self.reject(
                        command,
                        ErrorCategory::CommandRejected,
                        "development replay reconstruction requires persistent private sites",
                        Recoverability::RetrySameConnection,
                    )));
                }
                self.sites
                    .prepare_replace(replacement, command.generated_utc)
            }
            CommandType::DeleteMonitoredSite => {
                let Some(deletion) = command.arguments.delete_monitored_site.as_ref() else {
                    return Err(Box::new(self.reject(
                        command,
                        ErrorCategory::CommandRejected,
                        "deleting a monitored site requires its identity and expected revision",
                        Recoverability::RetrySameConnection,
                    )));
                };
                self.sites.prepare_delete(deletion)
            }
            _ => {
                return Err(Box::new(self.reject(
                    command,
                    ErrorCategory::CommandRejected,
                    "command is not a monitored-site mutation",
                    Recoverability::RetrySameConnection,
                )));
            }
        };
        let (candidate, site) =
            prepared.map_err(|error| Box::new(self.reject_site(command, &error)))?;
        Ok(PendingSiteChange {
            before: self.sites.clone(),
            candidate,
            site,
            deletion: command.command_type == CommandType::DeleteMonitoredSite,
        })
    }

    pub(crate) fn admit_site_write(
        &mut self,
        command: &Command,
    ) -> Result<PendingSiteChange, Box<CommandOutcome>> {
        if let Some(outcome) = self.preflight_command(command) {
            return Err(Box::new(outcome));
        }
        let change = self.prepare_site_change(command)?;
        self.apply_site_change(
            change.candidate.clone(),
            &change.site,
            change.deletion,
            SiteCommit::Preflight,
        )
        .map_err(|error| Box::new(self.reject_site_change(command, &error)))?;
        Ok(change)
    }

    pub(crate) fn reject_busy_site_write(&mut self, command: &Command) -> CommandOutcome {
        self.preflight_command(command).unwrap_or_else(|| {
            self.reject(
                command,
                ErrorCategory::ResourceExhausted,
                "one durable monitored-site change is already pending",
                Recoverability::RetrySameConnection,
            )
        })
    }

    pub(crate) fn fail_site_write(&mut self, command: &Command, reason: &str) -> CommandOutcome {
        self.sites.latch_recovery();
        self.pending_resnapshot = true;
        self.reject_site_change(
            command,
            &SiteRegistryError::Storage {
                operation: "background writer acknowledgement",
                reason: reason.to_owned(),
            }
            .into(),
        )
    }

    pub(crate) fn retry_terminal_site_write(
        &mut self,
        command: &Command,
        result: &CommandResult,
    ) -> CommandOutcome {
        if let Some(outcome) = self.retry_command(command) {
            return outcome;
        }
        // Rewind and receipt retirement can remove the stored response while
        // an uncertain writer still drains. Its one terminal result remains
        // owned by that worker; reattach a current snapshot, never rewrite it.
        let outcome = CommandOutcome {
            result: result.clone(),
            delta: None,
            snapshot: Some(self.snapshot()),
        };
        self.remember(command, &outcome);
        outcome
    }

    pub(crate) fn finish_site_write(
        &mut self,
        command: &Command,
        written: WrittenSiteChange,
    ) -> CommandOutcome {
        let WrittenSiteChange { change, result } = written;
        if let Err(error) = result {
            if change.candidate.recovery_required() {
                self.sites.latch_recovery();
                self.pending_resnapshot = true;
            }
            return self.reject_site_change(command, &error.into());
        }
        // Admission was already checked before the external effect. Rewind or
        // reconnect can change transport epochs while the one write is running;
        // neither revokes it nor permits installing its old native-state cut.
        if self.sites.recovery_required() || !self.sites.same_configuration(&change.before) {
            return self.fail_site_write(
                command,
                "registry changed before acknowledged write adoption",
            );
        }
        let delta = match self.apply_site_change(
            change.candidate,
            &change.site,
            change.deletion,
            SiteCommit::Written,
        ) {
            Ok(delta) => delta,
            Err(error) => {
                self.sites.latch_recovery();
                self.pending_resnapshot = true;
                return self.reject_site_change(command, &error);
            }
        };
        let snapshot = self.take_execution_snapshot();
        let delta = if snapshot.is_some() { None } else { delta };
        let mut result = self.completed_result(command, delta.as_ref().map(|delta| delta.sequence));
        result.artifact = Some(super::site_artifact(&change.site.site_id));
        let outcome = CommandOutcome {
            result,
            delta,
            snapshot,
        };
        self.remember(command, &outcome);
        outcome
    }

    pub(super) fn commit_site_change(
        &mut self,
        candidate: SiteRegistry,
        site: &MonitoredSite,
        deletion: bool,
    ) -> Result<Option<Delta>, BackendError> {
        self.apply_site_change(candidate, site, deletion, SiteCommit::Persist)
    }

    fn apply_site_change(
        &mut self,
        candidate: SiteRegistry,
        site: &MonitoredSite,
        deletion: bool,
        site_commit: SiteCommit,
    ) -> Result<Option<Delta>, BackendError> {
        let batch = if deletion {
            Vec::new()
        } else {
            crate::site::site_product_envelopes(site, &self.producer)?.into()
        };
        let prior = std::mem::replace(&mut self.sites, candidate);
        let result = if deletion {
            // Delete rotates and removes all coordinate-bearing history. Its
            // complete reconstruction is validated before the registry write.
            self.reset_site_cut(self.position_ns, site_commit)
                .map(|()| None)
        } else {
            self.publish_site_cut(batch, site_commit)
        };
        if result.is_err() || site_commit == SiteCommit::Preflight {
            let recovery = self.sites.recovery_required()
                || (result.is_err() && site_commit == SiteCommit::Written);
            self.sites = prior;
            if recovery {
                self.sites.latch_recovery();
                self.pending_resnapshot = true;
            }
        }
        result
    }

    pub(super) fn reject_site_change(
        &mut self,
        command: &Command,
        error: &BackendError,
    ) -> CommandOutcome {
        let recovery = self.sites.recovery_required();
        let mut outcome = self.rejection(
            command,
            if recovery || matches!(error, BackendError::Site(_)) {
                ErrorCategory::StorageFailure
            } else {
                ErrorCategory::CommandRejected
            },
            &if recovery {
                format!("{RECOVERY_QUALIFICATION}: {error}")
            } else {
                format!("site change was not committed: {error}")
            },
            if recovery {
                Recoverability::Fatal
            } else {
                Recoverability::RetrySameConnection
            },
        );
        outcome.snapshot = self.take_execution_snapshot();
        self.remember(command, &outcome);
        outcome
    }
}
