use super::tests::{command, site_draft};
use super::*;
use eew_protocol::{
    CommandArguments, DeleteMonitoredSite, ReplaceMonitoredSite, SitePersistencePolicy,
};
use std::path::Path;

fn persistent_service(path: &Path) -> BackendService {
    let limits = crate::test_support::limits();
    let registry =
        crate::site::SiteRegistry::load_local_file(path, limits.maximum_monitored_sites).unwrap();
    BackendService::new_with_site_registry(
        "service.demo.1",
        "epoch.demo.1",
        crate::test_support::producer(),
        crate::test_support::origin(),
        limits,
        registry,
    )
    .unwrap()
}

#[test]
fn failed_derived_site_revision_preserves_persistent_replacement() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("sites.json");
    let mut backend = persistent_service(&path);
    backend.mode = BackendMode::ArchiveReplay;
    backend.position_ns = 2_000_000_000;
    let site_id = create(&mut backend, "site.derived.setup")
        .result
        .artifact
        .unwrap()
        .id;
    let reference_id = identity(&format!("site-motion/{site_id}")).unwrap();
    let mut reference = backend.store.get(&reference_id).unwrap().clone();
    reference.revision = Revision::new(u64::MAX).unwrap();
    backend.store.apply(Operation::Upsert, reference).unwrap();
    let before_file = std::fs::read(&path).unwrap();
    let before_products = products(&backend);
    let before_site = backend.sites.get(&site_id).unwrap().clone();
    let sequence = backend.sequence();
    let mut replacement = site_draft();
    replacement.persistence = SitePersistencePolicy::LocalFile;
    replacement.latitude_degrees = 36.0;
    let request = command(
        "site.derived.replace",
        CommandType::ReplaceMonitoredSite,
        CommandArguments {
            replace_monitored_site: Some(ReplaceMonitoredSite {
                site_id: site_id.clone(),
                expected_revision: Revision::FIRST,
                replacement,
            }),
            ..Default::default()
        },
    );
    let outcome = backend.handle(&request).unwrap();
    assert_eq!(outcome.result.status, CommandStatus::Rejected);
    assert_eq!(std::fs::read(&path).unwrap(), before_file);
    assert_eq!(products(&backend), before_products);
    assert_eq!(backend.sequence(), sequence);
    assert_eq!(backend.sites.get(&site_id), Some(&before_site));
    assert_eq!(backend.handle(&request).unwrap(), outcome);
}

#[test]
fn known_storage_failure_aborts_products_and_allows_a_new_command_after_repair() {
    let directory = tempfile::tempdir().unwrap();
    let parent = directory.path().join("registry");
    std::fs::write(&parent, b"blocks directory creation").unwrap();
    let path = parent.join("sites.json");
    let mut backend = persistent_service(&path);
    let before_products = products(&backend);
    let sequence = backend.sequence();
    let outcome = create(&mut backend, "site.storage.fail");
    assert_eq!(outcome.result.status, CommandStatus::Rejected);
    assert_eq!(
        outcome.result.error.unwrap().category,
        ErrorCategory::StorageFailure
    );
    assert!(backend.sites.is_empty());
    assert!(!backend.sites.recovery_required());
    assert_eq!(products(&backend), before_products);
    assert_eq!(backend.sequence(), sequence);
    std::fs::remove_file(&parent).unwrap();
    let created = create(&mut backend, "site.storage.after-repair");
    assert_eq!(created.result.status, CommandStatus::Completed);
    assert_eq!(
        created.result.artifact.unwrap().id.as_str(),
        "site.local.00000000000000000001"
    );
    assert_eq!(
        crate::site::SiteRegistry::load_local_file(&path, backend.limits.maximum_monitored_sites)
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn lost_create_storage_acknowledgement_latches_and_restart_loads_actual_file() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("sites.json");
    let mut backend = persistent_service(&path);
    let before_products = products(&backend);
    let sequence = backend.sequence();
    backend.sites.fail_after_replacement = true;
    let outcome = create(&mut backend, "site.storage.uncertain");
    assert_eq!(outcome.result.status, CommandStatus::Rejected);
    assert_eq!(
        outcome.result.error.unwrap().recoverability,
        Recoverability::Fatal
    );
    assert_eq!(products(&backend), before_products);
    assert_eq!(backend.sequence(), sequence);
    assert!(backend.sites.is_empty());
    assert!(backend.sites.recovery_required());
    let snapshot = outcome.snapshot.unwrap();
    assert!(
        snapshot
            .qualification
            .unwrap()
            .contains("STORAGE OUTCOME UNCERTAIN")
    );
    assert!(
        !snapshot
            .capabilities
            .commands
            .contains(&CommandType::CreateMonitoredSite)
    );
    let actual_file = std::fs::read(&path).unwrap();
    assert_eq!(
        create(&mut backend, "site.storage.latched")
            .result
            .error
            .unwrap()
            .recoverability,
        Recoverability::Fatal
    );
    backend.reset_stream(0).unwrap();
    assert!(
        backend.sites.recovery_required(),
        "replay reset cannot clear a storage fault"
    );
    assert_eq!(std::fs::read(&path).unwrap(), actual_file);
    let mut restarted = persistent_service(&path);
    assert!(!restarted.sites.recovery_required());
    assert_eq!(restarted.sites.len(), 1);
    assert!(
        restarted
            .snapshot()
            .products
            .iter()
            .any(|p| p.product_kind == eew_protocol::ProductKind::MonitoredSiteState)
    );
    assert_eq!(
        create(&mut restarted, "site.storage.restart")
            .result
            .artifact
            .unwrap()
            .id
            .as_str(),
        "site.local.00000000000000000002"
    );
}

#[test]
fn lost_delete_storage_acknowledgement_keeps_failed_state_and_reload_erases_coordinates() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("sites.json");
    let mut backend = persistent_service(&path);
    let created = create(&mut backend, "site.delete.uncertain.setup");
    let site_id = created.result.artifact.unwrap().id;
    let before_products = products(&backend);
    let epoch = backend.stream_epoch.clone();
    let sequence = backend.sequence();
    backend.sites.fail_after_replacement = true;
    let deletion = command(
        "site.delete.uncertain",
        CommandType::DeleteMonitoredSite,
        CommandArguments {
            delete_monitored_site: Some(DeleteMonitoredSite {
                site_id: site_id.clone(),
                expected_revision: Revision::FIRST,
            }),
            ..Default::default()
        },
    );
    let outcome = backend.handle(&deletion).unwrap();
    assert_eq!(outcome.result.status, CommandStatus::Rejected);
    assert_eq!(
        outcome.result.error.as_ref().unwrap().recoverability,
        Recoverability::Fatal
    );
    assert_eq!(products(&backend), before_products);
    assert_eq!(backend.stream_epoch, epoch);
    assert_eq!(backend.sequence(), sequence);
    assert!(backend.sites.get(&site_id).is_some());
    assert!(backend.sites.recovery_required());
    assert_eq!(backend.handle(&deletion).unwrap(), outcome);
    let mut restarted = persistent_service(&path);
    assert!(restarted.sites.is_empty());
    let wire = serde_json::to_string(&restarted.snapshot()).unwrap();
    for value in ["Private home", "35.123456", "-117.654321"] {
        assert!(!wire.contains(value));
    }
}

fn create(backend: &mut BackendService, id: &str) -> CommandOutcome {
    let mut draft = site_draft();
    draft.persistence = SitePersistencePolicy::LocalFile;
    backend
        .handle(&command(
            id,
            CommandType::CreateMonitoredSite,
            CommandArguments {
                create_monitored_site: Some(draft),
                ..Default::default()
            },
        ))
        .unwrap()
}

fn products(backend: &BackendService) -> Vec<eew_protocol::ProductEnvelope> {
    backend.store.products().into_iter().cloned().collect()
}

#[test]
fn failed_site_create_does_not_persist_or_consume_identity() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("sites.json");
    let mut backend = persistent_service(&path);
    let before = products(&backend);
    let sequence = backend.sequence();
    backend.limits.maximum_delta_changes = 1;
    let mut draft = site_draft();
    draft.persistence = SitePersistencePolicy::LocalFile;
    let request = command(
        "site.create.capacity",
        CommandType::CreateMonitoredSite,
        CommandArguments {
            create_monitored_site: Some(draft),
            ..Default::default()
        },
    );
    let outcome = backend.handle(&request).unwrap();
    assert_eq!(outcome.result.status, CommandStatus::Rejected);
    assert_eq!(backend.handle(&request).unwrap(), outcome);
    assert!(backend.sites.is_empty());
    assert!(!path.exists());
    assert_eq!(products(&backend), before);
    assert_eq!(backend.sequence(), sequence);
    backend.limits.maximum_delta_changes = 1024;
    let created = create(&mut backend, "site.create.after-failure");
    assert_eq!(
        created.result.artifact.unwrap().id.as_str(),
        "site.local.00000000000000000001"
    );
}

#[test]
fn failed_site_replace_preserves_original_file_registry_and_products() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("sites.json");
    let mut backend = persistent_service(&path);
    let site_id = create(&mut backend, "site.replace.setup")
        .result
        .artifact
        .unwrap()
        .id;
    let before_file = std::fs::read(&path).unwrap();
    let before_site = backend.sites.get(&site_id).unwrap().clone();
    let before_products = products(&backend);
    let sequence = backend.sequence();
    let mut replacement = site_draft();
    replacement.persistence = SitePersistencePolicy::LocalFile;
    replacement.latitude_degrees = 36.0;
    backend.limits.maximum_delta_changes = 1;
    let request = command(
        "site.replace.capacity",
        CommandType::ReplaceMonitoredSite,
        CommandArguments {
            replace_monitored_site: Some(ReplaceMonitoredSite {
                site_id: site_id.clone(),
                expected_revision: Revision::FIRST,
                replacement,
            }),
            ..Default::default()
        },
    );
    let outcome = backend.handle(&request).unwrap();
    assert_eq!(outcome.result.status, CommandStatus::Rejected);
    assert_eq!(backend.handle(&request).unwrap(), outcome);
    assert_eq!(std::fs::read(&path).unwrap(), before_file);
    assert_eq!(backend.sites.get(&site_id), Some(&before_site));
    assert_eq!(products(&backend), before_products);
    assert_eq!(backend.sequence(), sequence);
}

#[test]
fn failed_site_delete_rebuild_preserves_file_stream_and_retry_receipts() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("sites.json");
    let mut backend = persistent_service(&path);
    let mut draft = site_draft();
    draft.persistence = SitePersistencePolicy::LocalFile;
    let creation = command(
        "site.delete.setup",
        CommandType::CreateMonitoredSite,
        CommandArguments {
            create_monitored_site: Some(draft),
            ..Default::default()
        },
    );
    let created = backend.handle(&creation).unwrap();
    let site_id = created.result.artifact.as_ref().unwrap().id.clone();
    let before_file = std::fs::read(&path).unwrap();
    let before_products = products(&backend);
    let sequence = backend.sequence();
    let epoch = backend.stream_epoch.clone();
    backend.stream_generation = u64::MAX;
    let deletion = command(
        "site.delete.rebuild-failure",
        CommandType::DeleteMonitoredSite,
        CommandArguments {
            delete_monitored_site: Some(DeleteMonitoredSite {
                site_id: site_id.clone(),
                expected_revision: Revision::FIRST,
            }),
            ..Default::default()
        },
    );
    let outcome = backend.handle(&deletion).unwrap();
    assert_eq!(outcome.result.status, CommandStatus::Rejected);
    assert_eq!(backend.handle(&deletion).unwrap(), outcome);
    assert_eq!(std::fs::read(&path).unwrap(), before_file);
    assert!(backend.sites.get(&site_id).is_some());
    assert_eq!(products(&backend), before_products);
    assert_eq!(backend.sequence(), sequence);
    assert_eq!(backend.stream_epoch, epoch);
    assert_eq!(backend.handle(&creation).unwrap(), created);
}
