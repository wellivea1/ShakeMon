use std::{
    collections::BTreeSet,
    ffi::OsString,
    fs,
    io::{self, Write},
    path::Path,
};

use eew_ingest::{HARD_MAX_STATIONXML_DOCUMENT_BYTES, StationXmlLimitConfig};
use eew_map_context::{HARD_MAX_QUANTIZED_CONTEXT_BYTES, HARD_MAX_SOURCE_INVENTORY_BYTES};
use serde::{Deserialize, Serialize};

use crate::TaskError;

const REGISTRY_PATH: &str = "config/parser-limit-dispositions-v1.json";
const REGISTRY_SCHEMA: &str = "eew.parser-limit-dispositions/1";
const MAX_REGISTRY_BYTES: u64 = 64 * 1024;
const SCOPE: &str = "Active-policy sanitizer verdicts apply only to the registered active-policy maximum plus one and never transfer to a larger dormant compiled maximum. Each entry identifies whether the selected repository path is an application, offline build, or verifier boundary. This registry is an engineering invariant, not a sanitizer result or production-activation authorization.";
const DORMANT_DISPOSITION: &str = "dormant_not_selected_by_current_repository_path";
const HARD_MAX_VERDICT: &str = "not_run_no_inherited_verdict";
const CAMPAIGN_SCOPE: &str = "exact_current_active_policy_maximum_plus_one";
const SELECTION_REQUIREMENTS: [&str; 4] = [
    "register_policy_change_before_protected_outcome_inspection",
    "update_shared_harness_hosted_matrix_windows_runner_and_boundary_documentation",
    "run_exact_source_owned_sanitizer_campaign_and_full_local_gate",
    "record_noninheritance_and_named_independent_security_review",
];

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct ParserLimitDispositionRegistry {
    schema_version: String,
    scope: String,
    entries: Vec<ParserLimitDisposition>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct ParserLimitDisposition {
    boundary_id: String,
    fuzz_target: String,
    active_policy_scope: String,
    repository_entry_point: String,
    active_policy_source: String,
    active_policy_max_bytes: u64,
    sanitizer_max_len_source: String,
    sanitizer_max_len_bytes: u64,
    current_campaign_scope: String,
    compiled_hard_max_source: String,
    compiled_hard_max_bytes: u64,
    compiled_hard_maximum_campaign_verdict: String,
    compiled_hard_maximum_selected_by_current_repository_path: bool,
    active_policy_verdict_applies_to_compiled_hard_maximum: bool,
    disposition: String,
    selection_requirements: Vec<String>,
}

pub(crate) fn run(
    root: &Path,
    mut arguments: impl Iterator<Item = OsString>,
) -> Result<(), TaskError> {
    if arguments.next().is_some() {
        return Err(disposition_error(
            "usage: cargo xtask parser-limit-dispositions",
        ));
    }
    let bytes = load_and_verify(root)?;
    io::stdout()
        .lock()
        .write_all(&bytes)
        .map_err(|source| TaskError::Io("write parser-limit disposition registry", source))
}

pub(crate) fn verify_committed(root: &Path) -> Result<(), TaskError> {
    load_and_verify(root).map(|_| ())
}

fn load_and_verify(root: &Path) -> Result<Vec<u8>, TaskError> {
    let path = root.join(REGISTRY_PATH);
    let metadata = fs::metadata(&path).map_err(|source| {
        disposition_error(format!(
            "could not inspect parser-limit disposition registry: {source}"
        ))
    })?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_REGISTRY_BYTES {
        return Err(disposition_error(format!(
            "parser-limit disposition registry must be a nonempty regular file no larger than {MAX_REGISTRY_BYTES} bytes"
        )));
    }
    let bytes = fs::read(&path).map_err(|source| {
        disposition_error(format!(
            "could not read parser-limit disposition registry: {source}"
        ))
    })?;
    let observed_len = u64::try_from(bytes.len()).map_err(|_| {
        disposition_error("parser-limit disposition registry byte count does not fit u64")
    })?;
    if observed_len != metadata.len() {
        return Err(disposition_error(
            "parser-limit disposition registry changed size while it was being read",
        ));
    }

    verify_registry_bytes(&bytes)?;
    verify_selected_asset_size(
        root,
        crate::map_context_source::INVENTORY_PATH,
        usize_to_u64(
            "pinned source-inventory policy",
            crate::map_context_source::PINNED_SOURCE_INVENTORY_BYTES,
        )?,
    )?;
    verify_selected_asset_size(
        root,
        &format!(
            "{}/{}",
            crate::map_context_package::ASSET_DIRECTORY,
            crate::map_context_package::PACKAGE_FILE
        ),
        crate::map_context_package::MAX_BUNDLED_PACKAGE_BYTES,
    )?;
    Ok(bytes)
}

fn verify_registry_bytes(bytes: &[u8]) -> Result<(), TaskError> {
    let observed: ParserLimitDispositionRegistry =
        serde_json::from_slice(bytes).map_err(|source| {
            disposition_error(format!(
                "could not parse strict parser-limit disposition registry: {source}"
            ))
        })?;
    validate_registry_invariants(&observed)?;

    let expected = expected_registry()?;
    if observed != expected {
        return Err(disposition_error(
            "parser-limit disposition registry does not match the compiled repository-policy, sanitizer-harness, and hard-maximum constants",
        ));
    }
    let mut canonical = serde_json::to_vec_pretty(&expected).map_err(|source| {
        disposition_error(format!(
            "could not serialize canonical parser-limit disposition registry: {source}"
        ))
    })?;
    canonical.push(b'\n');
    if bytes != canonical {
        return Err(disposition_error(
            "parser-limit disposition registry bytes are not the canonical generated representation",
        ));
    }
    Ok(())
}

fn validate_registry_invariants(
    registry: &ParserLimitDispositionRegistry,
) -> Result<(), TaskError> {
    if registry.schema_version != REGISTRY_SCHEMA || registry.scope != SCOPE {
        return Err(disposition_error(
            "parser-limit disposition registry schema or scope is not canonical",
        ));
    }
    if registry.entries.len() != 3 {
        return Err(disposition_error(
            "parser-limit disposition registry must contain exactly three dormant-limit entries",
        ));
    }

    let mut boundaries = BTreeSet::new();
    let mut targets = BTreeSet::new();
    for entry in &registry.entries {
        if !boundaries.insert(entry.boundary_id.as_str())
            || !targets.insert(entry.fuzz_target.as_str())
        {
            return Err(disposition_error(
                "parser-limit disposition registry contains a duplicate boundary or fuzz target",
            ));
        }
        let expected_max_len = entry
            .active_policy_max_bytes
            .checked_add(1)
            .ok_or_else(|| {
                disposition_error("active parser-policy maximum cannot be incremented")
            })?;
        if entry.active_policy_max_bytes == 0
            || entry.sanitizer_max_len_bytes != expected_max_len
            || entry.active_policy_max_bytes >= entry.compiled_hard_max_bytes
        {
            return Err(disposition_error(format!(
                "parser-limit disposition `{}` does not bind active maximum, maximum-plus-one campaign length, and larger compiled maximum",
                entry.boundary_id
            )));
        }
        if entry.current_campaign_scope != CAMPAIGN_SCOPE
            || entry.compiled_hard_maximum_campaign_verdict != HARD_MAX_VERDICT
            || entry.compiled_hard_maximum_selected_by_current_repository_path
            || entry.active_policy_verdict_applies_to_compiled_hard_maximum
            || entry.disposition != DORMANT_DISPOSITION
            || entry.selection_requirements != selection_requirements()
        {
            return Err(disposition_error(format!(
                "parser-limit disposition `{}` weakens the registered no-inheritance boundary",
                entry.boundary_id
            )));
        }
    }
    Ok(())
}

fn expected_registry() -> Result<ParserLimitDispositionRegistry, TaskError> {
    let stationxml_active = usize_to_u64(
        "default StationXML document policy",
        StationXmlLimitConfig::default().max_document_bytes,
    )?;
    let stationxml_harness = usize_to_u64(
        "StationXML sanitizer maximum length",
        crate::stationxml_fuzz::REGISTERED_STATIONXML_MAX_LEN,
    )?;
    if stationxml_active
        != usize_to_u64(
            "StationXML harness policy",
            crate::stationxml_fuzz::DEFAULT_MAX_DOCUMENT_BYTES,
        )?
    {
        return Err(disposition_error(
            "StationXML production default and sanitizer-harness policy disagree",
        ));
    }

    let source_active = usize_to_u64(
        "pinned source-inventory policy",
        crate::map_context_source::PINNED_SOURCE_INVENTORY_BYTES,
    )?;
    if source_active
        != usize_to_u64(
            "source-inventory sanitizer policy",
            crate::context_source_fuzz::PINNED_MAX_INVENTORY_BYTES,
        )?
    {
        return Err(disposition_error(
            "source-inventory repository and sanitizer-harness policies disagree",
        ));
    }

    let package_active = crate::map_context_package::MAX_BUNDLED_PACKAGE_BYTES;
    if package_active
        != usize_to_u64(
            "context-package sanitizer policy",
            crate::context_package_fuzz::BUNDLED_MAX_PACKAGE_BYTES,
        )?
    {
        return Err(disposition_error(
            "context-package repository and sanitizer-harness policies disagree",
        ));
    }

    Ok(ParserLimitDispositionRegistry {
        schema_version: REGISTRY_SCHEMA.to_owned(),
        scope: SCOPE.to_owned(),
        entries: vec![
            disposition(
                "stationxml_document_bytes",
                "stationxml",
                "repository_application_default",
                "repository StationXML application callers -> admit_stationxml(..., StationXmlLimits::default())",
                "eew_ingest::StationXmlLimitConfig::default().max_document_bytes",
                stationxml_active,
                "xtask::stationxml_fuzz::REGISTERED_STATIONXML_MAX_LEN",
                stationxml_harness,
                "eew_ingest::HARD_MAX_STATIONXML_DOCUMENT_BYTES",
                usize_to_u64(
                    "compiled StationXML hard maximum",
                    HARD_MAX_STATIONXML_DOCUMENT_BYTES,
                )?,
            ),
            disposition(
                "context_source_inventory_bytes",
                "context_source_inventory",
                "pinned_offline_build",
                "cargo xtask map-context -> admit_context_source_inventory(..., pinned_policy())",
                "xtask::map_context_source::PINNED_SOURCE_INVENTORY_BYTES",
                source_active,
                "xtask::context_source_fuzz::REGISTERED_CONTEXT_SOURCE_MAX_LEN",
                usize_to_u64(
                    "context-source sanitizer maximum length",
                    crate::context_source_fuzz::REGISTERED_CONTEXT_SOURCE_MAX_LEN,
                )?,
                "eew_map_context::HARD_MAX_SOURCE_INVENTORY_BYTES",
                usize_to_u64(
                    "compiled source-inventory hard maximum",
                    HARD_MAX_SOURCE_INVENTORY_BYTES,
                )?,
            ),
            disposition(
                "quantized_context_package_bytes",
                "context_package",
                "bundled_offline_verification",
                "cargo xtask map-context verify-bundled-natural-earth -> bundled_policy() -> decode_quantized_context_package(...)",
                "xtask::map_context_package::MAX_BUNDLED_PACKAGE_BYTES",
                package_active,
                "xtask::context_package_fuzz::REGISTERED_CONTEXT_PACKAGE_MAX_LEN",
                usize_to_u64(
                    "context-package sanitizer maximum length",
                    crate::context_package_fuzz::REGISTERED_CONTEXT_PACKAGE_MAX_LEN,
                )?,
                "eew_map_context::HARD_MAX_QUANTIZED_CONTEXT_BYTES",
                HARD_MAX_QUANTIZED_CONTEXT_BYTES,
            ),
        ],
    })
}

#[allow(clippy::too_many_arguments)]
fn disposition(
    boundary_id: &str,
    fuzz_target: &str,
    active_policy_scope: &str,
    repository_entry_point: &str,
    active_policy_source: &str,
    active_policy_max_bytes: u64,
    sanitizer_max_len_source: &str,
    sanitizer_max_len_bytes: u64,
    compiled_hard_max_source: &str,
    compiled_hard_max_bytes: u64,
) -> ParserLimitDisposition {
    ParserLimitDisposition {
        boundary_id: boundary_id.to_owned(),
        fuzz_target: fuzz_target.to_owned(),
        active_policy_scope: active_policy_scope.to_owned(),
        repository_entry_point: repository_entry_point.to_owned(),
        active_policy_source: active_policy_source.to_owned(),
        active_policy_max_bytes,
        sanitizer_max_len_source: sanitizer_max_len_source.to_owned(),
        sanitizer_max_len_bytes,
        current_campaign_scope: CAMPAIGN_SCOPE.to_owned(),
        compiled_hard_max_source: compiled_hard_max_source.to_owned(),
        compiled_hard_max_bytes,
        compiled_hard_maximum_campaign_verdict: HARD_MAX_VERDICT.to_owned(),
        compiled_hard_maximum_selected_by_current_repository_path: false,
        active_policy_verdict_applies_to_compiled_hard_maximum: false,
        disposition: DORMANT_DISPOSITION.to_owned(),
        selection_requirements: selection_requirements(),
    }
}

fn selection_requirements() -> Vec<String> {
    SELECTION_REQUIREMENTS
        .iter()
        .map(|requirement| (*requirement).to_owned())
        .collect()
}

fn verify_selected_asset_size(root: &Path, relative: &str, maximum: u64) -> Result<(), TaskError> {
    let metadata = fs::metadata(root.join(relative)).map_err(|source| {
        disposition_error(format!(
            "could not inspect selected parser-policy asset `{relative}`: {source}"
        ))
    })?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > maximum {
        return Err(disposition_error(format!(
            "selected parser-policy asset `{relative}` must be a nonempty regular file no larger than {maximum} bytes"
        )));
    }
    Ok(())
}

fn usize_to_u64(description: &str, value: usize) -> Result<u64, TaskError> {
    u64::try_from(value).map_err(|_| {
        disposition_error(format!(
            "{description} does not fit the registry's u64 field"
        ))
    })
}

fn disposition_error(message: impl Into<String>) -> TaskError {
    TaskError::ParserLimitDisposition(message.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn committed_registry_is_canonical_and_matches_compiled_boundaries() {
        let root = super::super::workspace_root().expect("workspace root");
        verify_committed(&root).expect("committed parser-limit registry");
    }

    #[test]
    fn active_campaigns_end_at_maximum_plus_one_below_the_hard_maximum() {
        let registry = expected_registry().expect("compiled registry");
        for entry in registry.entries {
            assert_eq!(
                entry.sanitizer_max_len_bytes,
                entry.active_policy_max_bytes + 1
            );
            assert!(entry.active_policy_max_bytes < entry.compiled_hard_max_bytes);
            assert_eq!(
                entry.compiled_hard_maximum_campaign_verdict,
                HARD_MAX_VERDICT
            );
        }
    }

    #[test]
    fn selecting_or_inheriting_a_dormant_hard_maximum_is_refused() {
        let mutations: [fn(&mut ParserLimitDisposition); 2] = [
            |entry: &mut ParserLimitDisposition| {
                entry.compiled_hard_maximum_selected_by_current_repository_path = true;
            },
            |entry: &mut ParserLimitDisposition| {
                entry.active_policy_verdict_applies_to_compiled_hard_maximum = true;
            },
        ];
        for mutate in mutations {
            let mut registry = expected_registry().expect("compiled registry");
            mutate(&mut registry.entries[0]);
            let mut bytes = serde_json::to_vec_pretty(&registry).expect("mutated registry");
            bytes.push(b'\n');
            assert!(verify_registry_bytes(&bytes).is_err());
        }
    }

    #[test]
    fn selected_assets_fit_the_registered_active_policies() {
        let root = super::super::workspace_root().expect("workspace root");
        verify_selected_asset_size(
            &root,
            crate::map_context_source::INVENTORY_PATH,
            usize_to_u64(
                "pinned source-inventory policy",
                crate::map_context_source::PINNED_SOURCE_INVENTORY_BYTES,
            )
            .expect("source policy fits u64"),
        )
        .expect("source inventory fits active policy");
        verify_selected_asset_size(
            &root,
            &format!(
                "{}/{}",
                crate::map_context_package::ASSET_DIRECTORY,
                crate::map_context_package::PACKAGE_FILE
            ),
            crate::map_context_package::MAX_BUNDLED_PACKAGE_BYTES,
        )
        .expect("bundled package fits active policy");
    }
}
