use std::{
    collections::BTreeSet,
    ffi::OsString,
    fs,
    io::{self, Write},
    path::{Component, Path},
};

use serde::{Deserialize, Serialize};

use crate::{TaskError, fuzz_smoke::FuzzSmokeReport};

const REGISTRY_PATH: &str = "config/parser-security-review-scope-v1.json";
const REGISTRY_SCHEMA: &str = "eew.parser-security-review-scope/1";
const MAX_REGISTRY_BYTES: u64 = 256 * 1024;
const SCOPE: &str = "Exact public source, parser-boundary, active campaign-limit, reviewed-corpus, and execution-policy inventory for commissioning an independent parser-security review. Campaign lineage, named people, findings, and verdicts belong in the canonical internal commissioning record; this public scope neither performs nor passes that review.";
const SOURCE_BINDING: &str = "A commissioning record must bind this canonical file to an exact public commit and tree and must separately hash every cited internal campaign report. A later source, corpus, limit, dependency, CI, or runner change makes that commissioning record stale until explicitly refreshed and reviewed.";
const NIGHTLY: &str = "nightly-2026-08-11";
const CARGO_FUZZ: &str = "0.13.2";
const RUNS: u64 = 100_000;
const TIMEOUT_SECONDS: u64 = 5;
const RSS_LIMIT_MIB: u64 = 1_024;

const REVIEW_CONTEXT_PATHS: [&str; 7] = [
    ".github/workflows/ci.yml",
    "Cargo.lock",
    "README.md",
    "config/parser-limit-dispositions-v1.json",
    "fuzz/Cargo.lock",
    "fuzz/Cargo.toml",
    "tools/run-windows-rt0-sanitizers.ps1",
];

const REVIEW_QUESTIONS: [&str; 8] = [
    "Does every target invoke the same byte-entry point and policy used by its listed repository caller without a sanitizing test-only fork?",
    "Are all allocation, decompression, recursion, count, length, and text-copy bounds enforced before attacker-controlled resource growth?",
    "Do compact corpus directives reach the claimed exact maximum and maximum-plus-one refusals without hiding a larger untested selected policy?",
    "Are accepted, rejected, truncated, duplicate, reordered, stale, and ambiguous inputs covered with deterministic provenance and minimized regressions?",
    "Can any error, diagnostic, log, path, identity, or provider field copy unbounded or unsafe attacker-controlled bytes?",
    "Do parser dependencies, unsafe-code boundaries, platform differences, and panic or timeout behavior match the recorded threat model?",
    "Are crash, hang, sanitizer, and differential findings assigned, minimized, retained, fixed, and regression-tested without deleting unfavorable evidence?",
    "Do dormant larger limits, future parsers, remote campaigns, transport authentication, and production activation remain explicitly outside inherited verdicts?",
];

const NON_CLAIMS: [&str; 7] = [
    "independent_review_performed_or_passed",
    "named_triage_owner_assigned",
    "sec_001_closed",
    "remote_or_longer_campaign_observed",
    "production_transport_authenticated_or_authorized",
    "absence_of_parser_or_memory_safety_defects",
    "production_or_operational_activation_authorized",
];

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct ReviewScopeRegistry {
    schema_version: String,
    scope: String,
    source_binding: String,
    campaign_policy: CampaignPolicy,
    review_requirements: ReviewRequirements,
    review_context_paths: Vec<String>,
    corpus_set: CorpusSetIdentity,
    targets: Vec<TargetInventory>,
    non_claims: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct CampaignPolicy {
    rustup_toolchain: String,
    cargo_fuzz_version: String,
    runs_per_target: u64,
    timeout_seconds: u64,
    rss_limit_mib: u64,
    hosted_matrix_path: String,
    clean_tree_windows_runner_path: String,
    sanitizer: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct ReviewRequirements {
    named_triage_owner_required_before_commission: bool,
    named_independent_reviewer_required_before_commission: bool,
    reviewer_independence_attestation_required: bool,
    exact_public_commit_and_tree_required: bool,
    exact_campaign_report_hashes_required: bool,
    findings_and_negative_results_must_be_retained: bool,
    review_questions: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct CorpusSetIdentity {
    schema_version: String,
    target_count: usize,
    total_corpus_files: usize,
    total_corpus_bytes: u64,
    total_deterministic_cases: u64,
    corpus_set_sha256: String,
    network_access: bool,
    raw_provider_data: bool,
    external_capture_data: bool,
    external_context_data: bool,
    sanitizer_instrumented: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct TargetInventory {
    target: String,
    fuzz_target_path: String,
    corpus_directory: String,
    corpus_files: usize,
    corpus_bytes: u64,
    deterministic_cases: u64,
    corpus_sha256: String,
    sanitizer_max_len_bytes: u64,
    campaign_boundary_relationship: String,
    production_limit_sources: Vec<String>,
    larger_limit_disposition_reference: Option<String>,
    review_source_paths: Vec<String>,
}

struct ExpectedTarget {
    target: &'static str,
    sanitizer_max_len_bytes: u64,
    campaign_boundary_relationship: &'static str,
    production_limit_sources: &'static [&'static str],
    larger_limit_disposition_reference: Option<&'static str>,
    review_source_paths: &'static [&'static str],
}

pub(crate) fn run(
    root: &Path,
    mut arguments: impl Iterator<Item = OsString>,
) -> Result<(), TaskError> {
    if arguments.next().is_some() {
        return Err(scope_error(
            "usage: cargo xtask parser-security-review-scope",
        ));
    }
    let report = crate::fuzz_smoke::verify_committed(root)?;
    let bytes = load_and_verify(root, &report)?;
    io::stdout()
        .lock()
        .write_all(&bytes)
        .map_err(|source| TaskError::Io("write parser-security review scope", source))
}

pub(crate) fn verify_committed(root: &Path, report: &FuzzSmokeReport) -> Result<(), TaskError> {
    load_and_verify(root, report).map(|_| ())
}

fn load_and_verify(root: &Path, report: &FuzzSmokeReport) -> Result<Vec<u8>, TaskError> {
    let path = root.join(REGISTRY_PATH);
    let metadata = fs::symlink_metadata(&path).map_err(|source| {
        scope_error(format!(
            "could not inspect parser-security review scope: {source}"
        ))
    })?;
    if metadata.file_type().is_symlink()
        || !metadata.is_file()
        || metadata.len() == 0
        || metadata.len() > MAX_REGISTRY_BYTES
    {
        return Err(scope_error(format!(
            "parser-security review scope must be a nonempty regular nonsymlink file no larger than {MAX_REGISTRY_BYTES} bytes"
        )));
    }
    let bytes = fs::read(&path).map_err(|source| {
        scope_error(format!(
            "could not read parser-security review scope: {source}"
        ))
    })?;
    if u64::try_from(bytes.len()).ok() != Some(metadata.len()) {
        return Err(scope_error(
            "parser-security review scope changed size while it was read",
        ));
    }
    verify_registry_bytes(root, &bytes, report)?;
    Ok(bytes)
}

fn verify_registry_bytes(
    root: &Path,
    bytes: &[u8],
    report: &FuzzSmokeReport,
) -> Result<(), TaskError> {
    let registry: ReviewScopeRegistry = serde_json::from_slice(bytes).map_err(|source| {
        scope_error(format!(
            "could not parse strict parser-security review scope: {source}"
        ))
    })?;
    validate_static_contract(&registry)?;
    validate_repository_bindings(root, &registry, report)?;

    let mut canonical = serde_json::to_vec_pretty(&registry).map_err(|source| {
        scope_error(format!(
            "could not serialize canonical parser-security review scope: {source}"
        ))
    })?;
    canonical.push(b'\n');
    if bytes != canonical {
        return Err(scope_error(
            "parser-security review scope bytes are not the canonical representation",
        ));
    }
    Ok(())
}

fn validate_static_contract(registry: &ReviewScopeRegistry) -> Result<(), TaskError> {
    if registry.schema_version != REGISTRY_SCHEMA
        || registry.scope != SCOPE
        || registry.source_binding != SOURCE_BINDING
    {
        return Err(scope_error(
            "parser-security review scope schema, scope, or source-binding contract is not canonical",
        ));
    }
    if registry.campaign_policy
        != (CampaignPolicy {
            rustup_toolchain: NIGHTLY.to_owned(),
            cargo_fuzz_version: CARGO_FUZZ.to_owned(),
            runs_per_target: RUNS,
            timeout_seconds: TIMEOUT_SECONDS,
            rss_limit_mib: RSS_LIMIT_MIB,
            hosted_matrix_path: ".github/workflows/ci.yml".to_owned(),
            clean_tree_windows_runner_path: "tools/run-windows-rt0-sanitizers.ps1".to_owned(),
            sanitizer: "address".to_owned(),
        })
    {
        return Err(scope_error(
            "parser-security campaign policy does not match the pinned repository policy",
        ));
    }
    if registry.review_requirements
        != (ReviewRequirements {
            named_triage_owner_required_before_commission: true,
            named_independent_reviewer_required_before_commission: true,
            reviewer_independence_attestation_required: true,
            exact_public_commit_and_tree_required: true,
            exact_campaign_report_hashes_required: true,
            findings_and_negative_results_must_be_retained: true,
            review_questions: strings(&REVIEW_QUESTIONS),
        })
    {
        return Err(scope_error(
            "parser-security review requirements were weakened or changed without a schema revision",
        ));
    }
    if registry.review_context_paths != strings(&REVIEW_CONTEXT_PATHS)
        || registry.non_claims != strings(&NON_CLAIMS)
    {
        return Err(scope_error(
            "parser-security review context or non-claim inventory is not canonical",
        ));
    }

    let expected = expected_targets();
    if registry.targets.len() != expected.len() {
        return Err(scope_error(format!(
            "parser-security review scope must contain exactly {} targets",
            expected.len()
        )));
    }
    let mut names = BTreeSet::new();
    for (target, expected) in registry.targets.iter().zip(expected) {
        if !names.insert(target.target.as_str()) {
            return Err(scope_error(
                "parser-security review scope contains duplicate targets",
            ));
        }
        let expected_fuzz_path = format!("fuzz/fuzz_targets/{}.rs", expected.target);
        let expected_corpus = format!("fuzz/corpus/{}", expected.target);
        if target.target != expected.target
            || target.fuzz_target_path != expected_fuzz_path
            || target.corpus_directory != expected_corpus
            || target.sanitizer_max_len_bytes != expected.sanitizer_max_len_bytes
            || target.campaign_boundary_relationship != expected.campaign_boundary_relationship
            || target.production_limit_sources != strings(expected.production_limit_sources)
            || target.larger_limit_disposition_reference
                != expected
                    .larger_limit_disposition_reference
                    .map(str::to_owned)
            || target.review_source_paths != strings(expected.review_source_paths)
        {
            return Err(scope_error(format!(
                "parser-security target `{}` does not match its canonical source and limit inventory",
                target.target
            )));
        }
        if target.corpus_files == 0
            || target.corpus_bytes == 0
            || target.deterministic_cases == 0
            || !is_sha256(&target.corpus_sha256)
        {
            return Err(scope_error(format!(
                "parser-security target `{}` has an invalid corpus identity",
                target.target
            )));
        }
        validate_unique_safe_paths(&target.review_source_paths, "review source")?;
    }
    validate_unique_safe_paths(&registry.review_context_paths, "review context")?;
    Ok(())
}

fn validate_repository_bindings(
    root: &Path,
    registry: &ReviewScopeRegistry,
    report: &FuzzSmokeReport,
) -> Result<(), TaskError> {
    if report.targets.len() != registry.targets.len()
        || registry.corpus_set.schema_version != report.schema_version
        || registry.corpus_set.target_count != report.targets.len()
        || registry.corpus_set.total_corpus_files != report.total_corpus_files
        || registry.corpus_set.total_corpus_bytes != report.total_corpus_bytes
        || registry.corpus_set.total_deterministic_cases != report.total_executed_cases
        || registry.corpus_set.corpus_set_sha256 != report.corpus_set_sha256
        || registry.corpus_set.network_access != report.network_access
        || registry.corpus_set.raw_provider_data != report.raw_provider_data
        || registry.corpus_set.external_capture_data != report.external_capture_data
        || registry.corpus_set.external_context_data != report.external_context_data
        || registry.corpus_set.sanitizer_instrumented != report.sanitizer_instrumented
        || !is_sha256(&registry.corpus_set.corpus_set_sha256)
    {
        return Err(scope_error(
            "parser-security aggregate corpus identity does not match the current deterministic smoke registry",
        ));
    }

    for (target, observed) in registry.targets.iter().zip(&report.targets) {
        if target.target != observed.target
            || target.corpus_directory != observed.corpus_directory
            || target.corpus_files != observed.corpus_files
            || target.corpus_bytes != observed.corpus_bytes
            || target.deterministic_cases != observed.executed_cases
            || target.corpus_sha256 != observed.corpus_sha256
        {
            return Err(scope_error(format!(
                "parser-security target `{}` does not match the current reviewed corpus",
                target.target
            )));
        }
        verify_regular_path(root, &target.fuzz_target_path)?;
        for path in &target.review_source_paths {
            verify_regular_path(root, path)?;
        }
    }
    for path in &registry.review_context_paths {
        verify_regular_path(root, path)?;
    }

    crate::parser_limit_dispositions::verify_committed(root)?;
    verify_selected_caller_limit_bindings(root)?;
    verify_fuzz_manifest(root, &registry.targets)?;
    verify_hosted_matrix(root, &registry.targets)?;
    verify_windows_runner(root, &registry.targets)?;
    Ok(())
}

fn verify_selected_caller_limit_bindings(root: &Path) -> Result<(), TaskError> {
    use crate::parser_caller_limits::{
        SELECTED_HTTP_MAXIMUM_HEADER_BYTES, SELECTED_HTTP_MAXIMUM_HEADER_FIELDS,
        SELECTED_INVENTORY_MAXIMUM_LINE_BYTES, SELECTED_LARGE_MAXIMUM_INVENTORY_ROWS,
        SELECTED_LARGE_MAXIMUM_RESPONSE_BYTES, SELECTED_STANDARD_MAXIMUM_INVENTORY_ROWS,
        SELECTED_STANDARD_MAXIMUM_RESPONSE_BYTES,
    };

    if SELECTED_HTTP_MAXIMUM_HEADER_BYTES == 0
        || SELECTED_HTTP_MAXIMUM_HEADER_FIELDS == 0
        || SELECTED_INVENTORY_MAXIMUM_LINE_BYTES == 0
        || SELECTED_STANDARD_MAXIMUM_INVENTORY_ROWS == 0
        || SELECTED_STANDARD_MAXIMUM_RESPONSE_BYTES >= SELECTED_LARGE_MAXIMUM_RESPONSE_BYTES
        || SELECTED_STANDARD_MAXIMUM_INVENTORY_ROWS >= SELECTED_LARGE_MAXIMUM_INVENTORY_ROWS
    {
        return Err(scope_error(
            "selected parser caller-limit constants are zero or not strictly ordered",
        ));
    }

    let bindings: [(&str, &[&str]); 7] = [
        (
            "xtask/src/provider_audit/documentation.rs",
            &[
                "SELECTED_HTTP_MAXIMUM_HEADER_BYTES as MAXIMUM_HEADER_BYTES",
                "SELECTED_HTTP_MAXIMUM_HEADER_FIELDS as MAXIMUM_HEADER_FIELDS",
                "SELECTED_STANDARD_MAXIMUM_RESPONSE_BYTES as MAXIMUM_BODY_BYTES",
            ],
        ),
        (
            "xtask/src/provider_audit/france_fdsn_metadata.rs",
            &[
                "SELECTED_STANDARD_MAXIMUM_RESPONSE_BYTES as MAXIMUM_BODY_BYTES_PER_RESPONSE",
                "SELECTED_STANDARD_MAXIMUM_INVENTORY_ROWS as MAXIMUM_ROWS_PER_RESPONSE",
                "SELECTED_INVENTORY_MAXIMUM_LINE_BYTES as MAXIMUM_LINE_BYTES",
            ],
        ),
        (
            "xtask/src/provider_audit/inventory_compare.rs",
            &[
                "SELECTED_LARGE_MAXIMUM_RESPONSE_BYTES as MAXIMUM_RESPONSE_BYTES",
                "SELECTED_LARGE_MAXIMUM_INVENTORY_ROWS as MAXIMUM_ROWS",
                "SELECTED_INVENTORY_MAXIMUM_LINE_BYTES as MAXIMUM_LINE_BYTES",
            ],
        ),
        (
            "xtask/src/provider_audit/inventory_compare/live.rs",
            &[
                "SELECTED_HTTP_MAXIMUM_HEADER_BYTES as MAXIMUM_HEADER_BYTES",
                "SELECTED_HTTP_MAXIMUM_HEADER_FIELDS as MAXIMUM_HEADER_FIELDS",
            ],
        ),
        (
            "xtask/src/provider_audit/inventory_compare/live/successor.rs",
            &[
                "SELECTED_STANDARD_MAXIMUM_RESPONSE_BYTES as MAXIMUM_RESPONSE_BYTES_PER_REQUEST",
                "SELECTED_STANDARD_MAXIMUM_INVENTORY_ROWS as MAXIMUM_ROWS_PER_RESPONSE",
            ],
        ),
        (
            "xtask/src/provider_audit/inventory_compare/parser.rs",
            &[
                "InventoryFuzzProfile::Standard",
                "InventoryFuzzProfile::Large",
                "decode_selected_response_overbound",
            ],
        ),
        (
            "xtask/src/provider_audit/http1.rs",
            &[
                "SELECTED_STANDARD_RESPONSE_LIMITS",
                "SELECTED_LARGE_RESPONSE_LIMITS",
                "decode_selected_limit_overbound",
            ],
        ),
    ];
    for (relative, markers) in bindings {
        let source = read_normalized(root, relative)?;
        if markers.iter().any(|marker| !source.contains(marker)) {
            return Err(scope_error(format!(
                "selected parser caller `{relative}` is missing a canonical shared-limit or harness binding"
            )));
        }
    }
    Ok(())
}

fn verify_fuzz_manifest(root: &Path, targets: &[TargetInventory]) -> Result<(), TaskError> {
    let manifest = read_normalized(root, "fuzz/Cargo.toml")?;
    if manifest.matches("[[bin]]").count() != targets.len() {
        return Err(scope_error(
            "fuzz/Cargo.toml target count does not match the parser-security inventory",
        ));
    }
    for target in targets {
        let expected = format!(
            "[[bin]]\nname = \"{}\"\npath = \"fuzz_targets/{}.rs\"\ntest = false\ndoc = false\nbench = false",
            target.target, target.target
        );
        if !manifest.contains(&expected) {
            return Err(scope_error(format!(
                "fuzz/Cargo.toml does not register exact target `{}`",
                target.target
            )));
        }
    }
    Ok(())
}

fn verify_hosted_matrix(root: &Path, targets: &[TargetInventory]) -> Result<(), TaskError> {
    let workflow = read_normalized(root, ".github/workflows/ci.yml")?;
    if workflow.matches("          - target:").count() != targets.len()
        || !workflow.contains("rustup toolchain install nightly-2026-08-11 --profile minimal")
        || !workflow.contains("cargo install cargo-fuzz --version 0.13.2 --locked")
        || !workflow
            .contains("-runs=100000 -max_len=${{ matrix.max_len }} -timeout=5 -rss_limit_mb=1024")
    {
        return Err(scope_error(
            "hosted sanitizer matrix target count or pinned campaign policy does not match the parser-security inventory",
        ));
    }
    for target in targets {
        let expected = format!(
            "          - target: {}\n            max_len: {}",
            target.target, target.sanitizer_max_len_bytes
        );
        if !workflow.contains(&expected) {
            return Err(scope_error(format!(
                "hosted sanitizer matrix does not match target `{}`",
                target.target
            )));
        }
    }
    Ok(())
}

fn verify_windows_runner(root: &Path, targets: &[TargetInventory]) -> Result<(), TaskError> {
    let runner = read_normalized(root, "tools/run-windows-rt0-sanitizers.ps1")?;
    if runner.matches("        MaxLength = ").count() != targets.len()
        || runner.matches("        Corpus = ").count() != targets.len()
        || !runner.contains("$pinnedNightly = 'nightly-2026-08-11'")
        || !runner.contains("$pinnedCargoFuzz = 'cargo-fuzz 0.13.2'")
    {
        return Err(scope_error(
            "Windows sanitizer runner target count or pinned toolchain does not match the parser-security inventory",
        ));
    }
    for target in targets {
        let quoted = format!("'{}'", target.target);
        if runner.matches(&quoted).count() != 2 {
            return Err(scope_error(format!(
                "Windows sanitizer runner selection lists do not contain target `{}` exactly twice",
                target.target
            )));
        }
        let corpus = target.corpus_directory.replace('/', "\\");
        let expected = format!(
            "    {} = [pscustomobject]@{{\n        Corpus = '{}'\n        MaxLength = {}\n    }}",
            target.target, corpus, target.sanitizer_max_len_bytes
        );
        if !runner.contains(&expected) {
            return Err(scope_error(format!(
                "Windows sanitizer runner policy does not match target `{}`",
                target.target
            )));
        }
    }
    Ok(())
}

fn read_normalized(root: &Path, relative: &str) -> Result<String, TaskError> {
    verify_regular_path(root, relative)?;
    fs::read_to_string(root.join(relative))
        .map(|text| text.replace("\r\n", "\n"))
        .map_err(|source| scope_error(format!("could not read `{relative}`: {source}")))
}

fn verify_regular_path(root: &Path, relative: &str) -> Result<(), TaskError> {
    validate_safe_path(relative)?;
    let metadata = fs::symlink_metadata(root.join(relative)).map_err(|source| {
        scope_error(format!(
            "could not inspect parser-security source `{relative}`: {source}"
        ))
    })?;
    if metadata.file_type().is_symlink() || !metadata.is_file() || metadata.len() == 0 {
        return Err(scope_error(format!(
            "parser-security source `{relative}` must be a nonempty regular nonsymlink file"
        )));
    }
    Ok(())
}

fn validate_unique_safe_paths(paths: &[String], label: &str) -> Result<(), TaskError> {
    let mut unique = BTreeSet::new();
    for path in paths {
        validate_safe_path(path)?;
        if !unique.insert(path.as_str()) {
            return Err(scope_error(format!(
                "parser-security {label} paths contain duplicate `{path}`"
            )));
        }
    }
    if paths.is_empty() {
        return Err(scope_error(format!(
            "parser-security {label} path inventory cannot be empty"
        )));
    }
    Ok(())
}

fn validate_safe_path(relative: &str) -> Result<(), TaskError> {
    if relative.is_empty()
        || relative.contains('\\')
        || Path::new(relative).is_absolute()
        || Path::new(relative)
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(scope_error(format!(
            "parser-security path `{relative}` must be a normalized repository-relative slash path"
        )));
    }
    Ok(())
}

fn is_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

fn scope_error(message: impl Into<String>) -> TaskError {
    TaskError::ParserSecurityReviewScope(message.into())
}

fn expected_targets() -> [ExpectedTarget; 16] {
    [
        ExpectedTarget {
            target: "configuration",
            sanitizer_max_len_bytes: 65_537,
            campaign_boundary_relationship: "exact_selected_application_configuration_maximum_plus_one",
            production_limit_sources: &["crates/eew-core/src/config.rs::MAX_CONFIGURATION_BYTES"],
            larger_limit_disposition_reference: None,
            review_source_paths: &["xtask/src/config_fuzz.rs", "crates/eew-core/src/config.rs"],
        },
        ExpectedTarget {
            target: "provider_audit",
            sanitizer_max_len_bytes: 524_292,
            campaign_boundary_relationship: "exact_largest_registered_seedlink3_wire_maximum_plus_one_with_additional_bounded_subparsers",
            production_limit_sources: &[
                "xtask/src/provider_audit/parser.rs::SEEDLINK3_INFO_MAX_WIRE_BYTES",
                "xtask/src/provider_audit/parser.rs::INFO_MAX_PAYLOAD_BYTES",
                "xtask/src/provider_audit/streams_xml.rs::registered_limits",
            ],
            larger_limit_disposition_reference: None,
            review_source_paths: &[
                "xtask/src/provider_audit/parser.rs",
                "xtask/src/provider_audit/streams_xml.rs",
            ],
        },
        ExpectedTarget {
            target: "inventory_text",
            sanitizer_max_len_bytes: 262_144,
            campaign_boundary_relationship: "bounded_semantic_harness_with_exact_selected_standard_and_large_response_maximum_plus_one_refusals_via_compact_seeds_no_exact_row_limit_verdict",
            production_limit_sources: &[
                "xtask/src/parser_caller_limits.rs::SELECTED_STANDARD_MAXIMUM_RESPONSE_BYTES",
                "xtask/src/parser_caller_limits.rs::SELECTED_LARGE_MAXIMUM_RESPONSE_BYTES",
                "xtask/src/parser_caller_limits.rs::SELECTED_INVENTORY_MAXIMUM_LINE_BYTES",
                "xtask/src/parser_caller_limits.rs::SELECTED_STANDARD_MAXIMUM_INVENTORY_ROWS",
                "xtask/src/parser_caller_limits.rs::SELECTED_LARGE_MAXIMUM_INVENTORY_ROWS",
            ],
            larger_limit_disposition_reference: None,
            review_source_paths: &[
                "xtask/src/parser_caller_limits.rs",
                "xtask/src/provider_audit/inventory_compare/parser.rs",
                "xtask/src/provider_audit/inventory_compare.rs",
                "xtask/src/provider_audit/france_fdsn_metadata.rs",
            ],
        },
        ExpectedTarget {
            target: "http_response",
            sanitizer_max_len_bytes: 262_144,
            campaign_boundary_relationship: "exact_selected_shared_header_byte_header_field_and_standard_large_body_maximum_plus_one_refusals_via_compact_seeds",
            production_limit_sources: &[
                "xtask/src/parser_caller_limits.rs::SELECTED_HTTP_MAXIMUM_HEADER_BYTES",
                "xtask/src/parser_caller_limits.rs::SELECTED_HTTP_MAXIMUM_HEADER_FIELDS",
                "xtask/src/parser_caller_limits.rs::SELECTED_STANDARD_MAXIMUM_RESPONSE_BYTES",
                "xtask/src/parser_caller_limits.rs::SELECTED_LARGE_MAXIMUM_RESPONSE_BYTES",
            ],
            larger_limit_disposition_reference: None,
            review_source_paths: &[
                "xtask/src/parser_caller_limits.rs",
                "xtask/src/provider_audit/http1.rs",
                "xtask/src/provider_audit/https.rs",
                "xtask/src/provider_audit/documentation.rs",
                "xtask/src/provider_audit/france_fdsn_metadata.rs",
                "xtask/src/provider_audit/inventory_compare/live/successor.rs",
            ],
        },
        ExpectedTarget {
            target: "capture_envelope",
            sanitizer_max_len_bytes: 16_842_775,
            campaign_boundary_relationship: "exact_header_and_payload_maximum_plus_one_refusals_via_compact_seeds",
            production_limit_sources: &[
                "crates/eew-capture/src/envelope.rs::MAX_CAPTURE_HEADER_BYTES",
                "crates/eew-capture/src/envelope.rs::MAX_CAPTURE_PAYLOAD_BYTES",
            ],
            larger_limit_disposition_reference: None,
            review_source_paths: &[
                "xtask/src/capture_fuzz.rs",
                "crates/eew-capture/src/envelope.rs",
            ],
        },
        ExpectedTarget {
            target: "capture_manifest",
            sanitizer_max_len_bytes: 262_144,
            campaign_boundary_relationship: "bounded_harness_with_exact_manifest_maximum_plus_one_refusal_via_compact_seed",
            production_limit_sources: &[
                "crates/eew-capture/src/manifest.rs::MAX_CAPTURE_MANIFEST_BYTES",
            ],
            larger_limit_disposition_reference: None,
            review_source_paths: &[
                "xtask/src/capture_fuzz.rs",
                "crates/eew-capture/src/manifest.rs",
            ],
        },
        ExpectedTarget {
            target: "capture_v2",
            sanitizer_max_len_bytes: 524_288,
            campaign_boundary_relationship: "bounded_multi_reader_harness_with_compact_declared_limit_cases_no_global_maximum_verdict",
            production_limit_sources: &[
                "crates/eew-capture/src/format_v2.rs::MAX_CAPTURE_FORMAT_V2_MANIFEST_BYTES",
                "crates/eew-capture/src/format_v2.rs::MAX_CAPTURE_FORMAT_V2_UNCOMPRESSED_BODY_BYTES",
                "crates/eew-capture/src/format_v2.rs::MAX_CAPTURE_FORMAT_V2_CHUNK_BYTES",
            ],
            larger_limit_disposition_reference: None,
            review_source_paths: &[
                "xtask/src/capture_v2_fuzz.rs",
                "crates/eew-capture/src/format_v2.rs",
                "crates/eew-capture/src/format_v2_owner.rs",
            ],
        },
        ExpectedTarget {
            target: "capture_run_ledger",
            sanitizer_max_len_bytes: 66_048,
            campaign_boundary_relationship: "bounded_filename_harness_with_exact_object_maximum_plus_one_refusal",
            production_limit_sources: &[
                "crates/eew-capture/src/run_ledger.rs::MAX_CAPTURE_RUN_LEDGER_OBJECT_BYTES",
            ],
            larger_limit_disposition_reference: None,
            review_source_paths: &[
                "xtask/src/capture_run_ledger_fuzz.rs",
                "crates/eew-capture/src/run_ledger.rs",
                "crates/eew-capture/src/run_ledger_v2.rs",
            ],
        },
        ExpectedTarget {
            target: "acquisition_exposure",
            sanitizer_max_len_bytes: 66_048,
            campaign_boundary_relationship: "bounded_filename_harness_with_exact_object_maximum_plus_one_refusal",
            production_limit_sources: &[
                "crates/eew-capture/src/acquisition_exposure.rs::MAX_ACQUISITION_EXPOSURE_OBJECT_BYTES",
            ],
            larger_limit_disposition_reference: None,
            review_source_paths: &[
                "xtask/src/acquisition_exposure_fuzz.rs",
                "crates/eew-capture/src/acquisition_exposure.rs",
            ],
        },
        ExpectedTarget {
            target: "raw_capture_activation",
            sanitizer_max_len_bytes: 262_656,
            campaign_boundary_relationship: "bounded_harness_with_exact_activation_object_maximum_plus_one_refusal",
            production_limit_sources: &[
                "crates/eew-core/src/raw_capture_activation.rs::MAX_RAW_CAPTURE_ACTIVATION_BYTES",
            ],
            larger_limit_disposition_reference: None,
            review_source_paths: &[
                "xtask/src/raw_capture_activation_fuzz.rs",
                "crates/eew-core/src/raw_capture_activation.rs",
            ],
        },
        ExpectedTarget {
            target: "rt0_control",
            sanitizer_max_len_bytes: 262_146,
            campaign_boundary_relationship: "bounded_multi_schema_harness_with_compact_per_reader_cases_no_single_global_maximum_verdict",
            production_limit_sources: &[
                "xtask/src/rt0_control_fuzz.rs::MAX_DECODED_SEED_BYTES",
                "crates/eew-core/src/rt0_control.rs::reader_limits",
                "crates/eew-core/src/rt0_logging.rs::ordinary_log_reader_limit",
            ],
            larger_limit_disposition_reference: None,
            review_source_paths: &[
                "xtask/src/rt0_control_fuzz.rs",
                "crates/eew-core/src/rt0_control.rs",
                "crates/eew-core/src/rt0_deletion.rs",
                "crates/eew-core/src/rt0_format_v2_owner.rs",
                "crates/eew-core/src/rt0_logging.rs",
                "crates/eew-core/src/rt0_reference_host.rs",
                "crates/eew-core/src/rt0_windows_host_verification.rs",
            ],
        },
        ExpectedTarget {
            target: "rt0_windows_host_verifier",
            sanitizer_max_len_bytes: 1_048_577,
            campaign_boundary_relationship: "exact_private_input_maximum_plus_one_refusal",
            production_limit_sources: &[
                "xtask/src/rt0_windows_host_verifier.rs::MAX_PRIVATE_INPUT_BYTES",
            ],
            larger_limit_disposition_reference: None,
            review_source_paths: &["xtask/src/rt0_windows_host_verifier.rs"],
        },
        ExpectedTarget {
            target: "context_manifest",
            sanitizer_max_len_bytes: 65_537,
            campaign_boundary_relationship: "exact_selected_and_compiled_hard_manifest_maximum_plus_one_refusal",
            production_limit_sources: &[
                "crates/eew-map-context/src/manifest.rs::HARD_MAX_CONTEXT_MANIFEST_BYTES",
            ],
            larger_limit_disposition_reference: None,
            review_source_paths: &[
                "xtask/src/context_manifest_fuzz.rs",
                "crates/eew-map-context/src/manifest.rs",
            ],
        },
        ExpectedTarget {
            target: "context_package",
            sanitizer_max_len_bytes: 2_097_153,
            campaign_boundary_relationship: "exact_selected_bundled_policy_maximum_plus_one_larger_compiled_limit_dormant",
            production_limit_sources: &[
                "xtask/src/map_context_package.rs::MAX_BUNDLED_PACKAGE_BYTES",
                "crates/eew-map-context/src/package.rs::HARD_MAX_QUANTIZED_CONTEXT_BYTES",
            ],
            larger_limit_disposition_reference: Some(
                "config/parser-limit-dispositions-v1.json#quantized_context_package_bytes",
            ),
            review_source_paths: &[
                "xtask/src/context_package_fuzz.rs",
                "xtask/src/map_context_package.rs",
                "crates/eew-map-context/src/package.rs",
            ],
        },
        ExpectedTarget {
            target: "context_source_inventory",
            sanitizer_max_len_bytes: 16_385,
            campaign_boundary_relationship: "exact_selected_pinned_policy_maximum_plus_one_larger_compiled_limit_dormant",
            production_limit_sources: &[
                "xtask/src/map_context_source.rs::PINNED_SOURCE_INVENTORY_BYTES",
                "crates/eew-map-context/src/source.rs::HARD_MAX_SOURCE_INVENTORY_BYTES",
            ],
            larger_limit_disposition_reference: Some(
                "config/parser-limit-dispositions-v1.json#context_source_inventory_bytes",
            ),
            review_source_paths: &[
                "xtask/src/context_source_fuzz.rs",
                "xtask/src/map_context_source.rs",
                "crates/eew-map-context/src/source.rs",
            ],
        },
        ExpectedTarget {
            target: "stationxml",
            sanitizer_max_len_bytes: 16_777_217,
            campaign_boundary_relationship: "exact_selected_application_default_maximum_plus_one_larger_compiled_limit_dormant",
            production_limit_sources: &[
                "crates/eew-ingest/src/stationxml.rs::StationXmlLimitConfig::default",
                "crates/eew-ingest/src/stationxml.rs::HARD_MAX_STATIONXML_DOCUMENT_BYTES",
            ],
            larger_limit_disposition_reference: Some(
                "config/parser-limit-dispositions-v1.json#stationxml_document_bytes",
            ),
            review_source_paths: &[
                "xtask/src/stationxml_fuzz.rs",
                "crates/eew-ingest/src/stationxml.rs",
            ],
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn committed_scope_is_canonical_and_matches_current_repository() {
        let root = super::super::workspace_root().expect("workspace root");
        let report = crate::fuzz_smoke::verify_committed(&root).expect("fuzz report");
        verify_committed(&root, &report).expect("committed parser-security review scope");
    }

    #[test]
    fn changed_limit_or_weakened_role_requirement_is_refused() {
        let root = super::super::workspace_root().expect("workspace root");
        let bytes = fs::read(root.join(REGISTRY_PATH)).expect("scope bytes");
        let registry: ReviewScopeRegistry = serde_json::from_slice(&bytes).expect("scope json");

        let mut changed_limit = registry.clone();
        changed_limit.targets[0].sanitizer_max_len_bytes += 1;
        assert!(validate_static_contract(&changed_limit).is_err());

        let mut weakened = registry;
        weakened
            .review_requirements
            .named_independent_reviewer_required_before_commission = false;
        assert!(validate_static_contract(&weakened).is_err());
    }
}
