//! One prepared site registry/product cut before optional disk replacement.
use super::{
    BackendError, BackendService, Command, CommandOutcome, Delta, ErrorCategory, Recoverability,
};
use crate::site::SiteRegistry;
use eew_protocol::{CommandType, MonitoredSite};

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
    pub(super) fn commit_site_change(
        &mut self,
        candidate: SiteRegistry,
        site: &MonitoredSite,
        deletion: bool,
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
            self.reset_stream_cut(self.position_ns, true).map(|()| None)
        } else {
            self.publish_site_cut(batch)
        };
        if result.is_err() {
            let recovery = self.sites.recovery_required();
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
            if matches!(error, BackendError::Site(_)) {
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
