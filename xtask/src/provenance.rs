use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    ffi::{OsStr, OsString},
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    process::Command,
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use crate::TaskError;

mod cargo_sbom;
mod python_sbom;
mod source_tar;

const CURATED_SCHEMA: &str = "eew.provenance-curated-records/1";
const INVENTORY_SCHEMA: &str = "eew.provenance-inventory/2";
const CURATED_PATH: &str = "internal/provenance/curated-records-v1.json";
const INTERNAL_REFERENCE_DIRECTORY: &str = "internal/user sources";
const PYTHON_LOCK_PATH: &str = "research/eew-reference/uv.lock";
const REPORT_DIRECTORY: &str = "internal/evidence/reports";
const INVENTORY_SCOPE: &str = "GPL-3.0-only project workspace, locked Rust and Python dependency graphs, curated external dataset/model/provider records, pinned repository tools/actions, generated artifacts, and internal references";
const PYPI_REGISTRY: &str = "https://pypi.org/simple";
const PYPI_FILE_PREFIX: &str = "https://files.pythonhosted.org/packages/";
const MAX_PYTHON_LOCK_PACKAGES: usize = 256;
const MAX_PYTHON_ARTIFACT_SIZE_BYTES: u64 = 1_073_741_824;

pub(crate) fn run(
    root: &Path,
    mut arguments: impl Iterator<Item = OsString>,
) -> Result<(), TaskError> {
    let first = arguments.next();
    if first.as_deref() == Some(OsStr::new("cargo-sbom")) {
        return cargo_sbom::run(root, arguments);
    }
    if first.as_deref() == Some(OsStr::new("python-sbom")) {
        return python_sbom::run(root, arguments);
    }
    if first.as_deref() == Some(OsStr::new("verify-source-tar")) {
        return source_tar::run(root, arguments);
    }
    let output_argument = match (first, arguments.next(), arguments.next()) {
        (Some(flag), Some(path), None) if flag == OsStr::new("--output") => PathBuf::from(path),
        _ => {
            return Err(TaskError::Provenance(
                "usage: cargo xtask provenance --output internal/evidence/reports/<file>.json"
                    .to_owned(),
            ));
        }
    };
    let output_path = validate_output_path(root, &output_argument)?;
    let curated_path = root.join(CURATED_PATH);
    let curated_bytes = fs::read(&curated_path).map_err(|source| {
        TaskError::Provenance(format!(
            "could not read {}: {source}",
            curated_path.display()
        ))
    })?;
    let curated: CuratedRecords = serde_json::from_slice(&curated_bytes).map_err(|source| {
        TaskError::Provenance(format!(
            "could not parse {}: {source}",
            curated_path.display()
        ))
    })?;
    if curated.schema_version != CURATED_SCHEMA {
        return Err(TaskError::Provenance(format!(
            "unsupported curated-record schema `{}`",
            curated.schema_version
        )));
    }

    let cargo_lock_path = root.join("Cargo.lock");
    let cargo_lock_bytes = fs::read(&cargo_lock_path).map_err(|source| {
        TaskError::Provenance(format!(
            "could not read {}: {source}",
            cargo_lock_path.display()
        ))
    })?;
    let cargo_lock = CargoLock::parse(&cargo_lock_bytes)?;
    let cargo_checksums = cargo_lock.checksums()?;
    let python_lock_path = root.join(PYTHON_LOCK_PATH);
    let python_lock_bytes = fs::read(&python_lock_path).map_err(|source| {
        TaskError::Provenance(format!(
            "could not read {}: {source}",
            python_lock_path.display()
        ))
    })?;
    let python_lock = UvLock::parse(&python_lock_bytes)?;
    let metadata = cargo_metadata(root, &[])?;
    let generated_at_utc = OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .map_err(|source| TaskError::Provenance(format!("could not format UTC time: {source}")))?;
    let mut records = curated.records;
    records.extend(internal_reference_records(root, &generated_at_utc)?);
    records.extend(cargo_records(
        &metadata,
        &cargo_checksums,
        &generated_at_utc,
    )?);
    records.extend(python_records(&python_lock, &generated_at_utc)?);
    records.sort_by(|left, right| left.id.cmp(&right.id));
    validate_records(&records)?;

    let components = workspace_components(root, &metadata)?;
    let cargo_package_count = records
        .iter()
        .filter(|record| record.id.starts_with("cargo-crates-io:"))
        .count();
    let python_package_count = records
        .iter()
        .filter(|record| record.id.starts_with("python-pypi:"))
        .count();
    let internal_reference_record_count = records
        .iter()
        .filter(|record| record.id.starts_with("internal-reference:"))
        .count();
    let curated_record_count = records.len().saturating_sub(
        cargo_package_count
            .saturating_add(python_package_count)
            .saturating_add(internal_reference_record_count),
    );
    let inventory = Inventory {
        schema_version: INVENTORY_SCHEMA.to_owned(),
        generated_at_utc,
        generator: "cargo xtask provenance".to_owned(),
        inventory_scope: INVENTORY_SCOPE.to_owned(),
        source_evidence: SourceEvidence {
            cargo_lock: FileEvidence {
                path: "Cargo.lock".to_owned(),
                sha256: sha256_bytes(&cargo_lock_bytes),
            },
            python_lock: FileEvidence {
                path: PYTHON_LOCK_PATH.to_owned(),
                sha256: sha256_bytes(&python_lock_bytes),
            },
            curated_records: FileEvidence {
                path: CURATED_PATH.to_owned(),
                sha256: sha256_bytes(&curated_bytes),
            },
        },
        summary: InventorySummary {
            workspace_component_count: components.len(),
            cargo_package_count,
            python_package_count,
            curated_record_count,
            internal_reference_record_count,
            total_provenance_record_count: records.len(),
        },
        workspace_components: components,
        absence_assertions: AbsenceAssertions {
            scientific_models: "none adopted or implemented".to_owned(),
            model_weights: "none present".to_owned(),
            external_datasets: "one deterministic Natural Earth-derived 1:110m cartographic context package is bundled with exact source/build/rights provenance; upstream source GeoJSON is absent, and no external scientific dataset is adopted".to_owned(),
            scientific_coefficients: "none present".to_owned(),
            scientific_patent_scope: "none implemented; future method-level patent/FTO review remains mandatory".to_owned(),
        },
        distribution_status: "project-authored material is GPL-3.0-only; public release remains blocked pending reviewed history, complete third-party notices/SBOM, provider and external-artifact rights, security review, and release legal approval".to_owned(),
        records,
    };
    let mut encoded = serde_json::to_vec_pretty(&inventory).map_err(|source| {
        TaskError::Provenance(format!(
            "could not serialize provenance inventory: {source}"
        ))
    })?;
    encoded.push(b'\n');
    write_new_atomically(&output_path, &encoded)?;
    writeln!(
        std::io::stdout().lock(),
        "wrote {} provenance records ({} locked Cargo packages, {} locked Python packages) to {}",
        inventory.summary.total_provenance_record_count,
        inventory.summary.cargo_package_count,
        inventory.summary.python_package_count,
        output_path.display()
    )
    .map_err(|source| TaskError::Provenance(format!("could not write diagnostic: {source}")))?;
    Ok(())
}

fn internal_reference_records(
    root: &Path,
    observed_at_utc: &str,
) -> Result<Vec<ProvenanceRecord>, TaskError> {
    let reference_root = root.join(INTERNAL_REFERENCE_DIRECTORY);
    if !reference_root.exists() {
        return Ok(Vec::new());
    }
    let mut pending_directories = vec![reference_root];
    let mut files = Vec::new();
    while let Some(directory) = pending_directories.pop() {
        let mut entries = fs::read_dir(&directory)
            .map_err(|source| {
                TaskError::Provenance(format!(
                    "could not inspect internal reference directory {}: {source}",
                    directory.display()
                ))
            })?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|source| {
                TaskError::Provenance(format!(
                    "could not read an internal reference entry under {}: {source}",
                    directory.display()
                ))
            })?;
        entries.sort_by_key(std::fs::DirEntry::path);
        for entry in entries {
            let file_type = entry.file_type().map_err(|source| {
                TaskError::Provenance(format!(
                    "could not inspect internal reference entry {}: {source}",
                    entry.path().display()
                ))
            })?;
            if file_type.is_symlink() {
                return Err(TaskError::Provenance(format!(
                    "internal reference symlinks are not allowed: {}",
                    entry.path().display()
                )));
            }
            if file_type.is_dir() {
                pending_directories.push(entry.path());
            } else if file_type.is_file()
                && entry
                    .path()
                    .extension()
                    .is_some_and(|extension| extension.to_string_lossy().eq_ignore_ascii_case("md"))
            {
                files.push(entry.path());
            }
        }
    }
    files.sort();

    files
        .into_iter()
        .map(|path| {
            let relative = path.strip_prefix(root).map_err(|source| {
                TaskError::Provenance(format!(
                    "internal reference {} is outside repository root: {source}",
                    path.display()
                ))
            })?;
            let relative_path = slash_path(relative);
            let path_hash = sha256_bytes(relative_path.as_bytes());
            let stable_suffix = path_hash.get(..16).ok_or_else(|| {
                TaskError::Provenance("could not construct internal-reference id".to_owned())
            })?;
            let content_hash = sha256_canonical_lf_file(&path)?;
            let name = path
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .ok_or_else(|| {
                    TaskError::Provenance(format!(
                        "internal reference has no file stem: {}",
                        path.display()
                    ))
                })?;
            Ok(ProvenanceRecord {
                id: format!("internal-reference:{stable_suffix}"),
                name,
                kind: "generated".to_owned(),
                version: format!("sha256:{content_hash}"),
                source: format!("workspace://{relative_path}"),
                retrieved_at: observed_at_utc.to_owned(),
                license_expression: "UNKNOWN".to_owned(),
                license_files: Vec::new(),
                copyright_holders: Vec::new(),
                patent_or_fto_notes: "Reference-only catalog; no listed scientific method or implementation is adopted by inclusion.".to_owned(),
                model_weight_terms: "Listed model links are discovery references only; no weights are present or approved.".to_owned(),
                data_terms: "Reference text and URLs only; listed feeds and datasets are not copied, accessed, adopted, or cleared for redistribution by inclusion.".to_owned(),
                redistribution_allowed: "unknown".to_owned(),
                attribution_required: "Keep internal until authorship, source quotations, and redistribution rights are reviewed.".to_owned(),
                citation: String::new(),
                integration_mode: "reference-only".to_owned(),
                clean_room_record: None,
                region_and_instruments: "Catalog coverage only; no region or instrument is selected.".to_owned(),
                generated_method: "SHA-256 over the user-supplied internal Markdown file after canonical CRLF-to-LF conversion required by the repository text attribute; contents are not embedded in this inventory.".to_owned(),
                reviewer: "automated extraction; authorship/license review pending".to_owned(),
                review_date: String::new(),
                known_limitations: vec![
                    "URL inclusion is not a fresh availability, accuracy, license, provider-terms, or scientific review.".to_owned(),
                    "The catalog is excluded from the future public source export.".to_owned(),
                ],
                canonical_repository: None,
                package_source: None,
                package_checksum_sha256: None,
                dependency_roles: vec!["reference-catalog".to_owned()],
            })
        })
        .collect()
}

fn validate_output_path(root: &Path, requested: &Path) -> Result<PathBuf, TaskError> {
    if requested.is_absolute() {
        return Err(TaskError::Provenance(
            "provenance output must be a repository-relative path".to_owned(),
        ));
    }
    let output = root.join(requested);
    let parent = output.parent().ok_or_else(|| {
        TaskError::Provenance("provenance output has no parent directory".to_owned())
    })?;
    let expected = fs::canonicalize(root.join(REPORT_DIRECTORY)).map_err(|source| {
        TaskError::Provenance(format!("could not resolve {REPORT_DIRECTORY}: {source}"))
    })?;
    let actual = fs::canonicalize(parent).map_err(|source| {
        TaskError::Provenance(format!(
            "could not resolve output directory {}: {source}",
            parent.display()
        ))
    })?;
    if actual != expected {
        return Err(TaskError::Provenance(format!(
            "provenance output must be directly under {REPORT_DIRECTORY}"
        )));
    }
    Ok(output)
}

fn cargo_metadata(root: &Path, options: &[&str]) -> Result<CargoMetadata, TaskError> {
    let cargo = env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo"));
    let output = Command::new(&cargo)
        .args(["metadata", "--format-version", "1", "--locked"])
        .args(options)
        .current_dir(root)
        .output()
        .map_err(|source| {
            TaskError::Provenance(format!(
                "could not start `{}` metadata: {source}",
                cargo.to_string_lossy()
            ))
        })?;
    if !output.status.success() {
        return Err(TaskError::Provenance(format!(
            "cargo metadata failed with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    serde_json::from_slice(&output.stdout)
        .map_err(|source| TaskError::Provenance(format!("invalid cargo metadata JSON: {source}")))
}

fn cargo_records(
    metadata: &CargoMetadata,
    cargo_checksums: &BTreeMap<LockPackageKey, String>,
    observed_at_utc: &str,
) -> Result<Vec<ProvenanceRecord>, TaskError> {
    let direct_roles = direct_dependency_roles(metadata);
    let mut records = Vec::new();
    for package in metadata
        .packages
        .iter()
        .filter(|package| package.source.is_some())
    {
        let source = package.source.as_deref().ok_or_else(|| {
            TaskError::Provenance(format!(
                "missing source for {} {}",
                package.name, package.version
            ))
        })?;
        let lock_key = LockPackageKey {
            name: package.name.clone(),
            version: package.version.clone(),
            source: source.to_owned(),
        };
        let package_checksum_sha256 = cargo_checksums.get(&lock_key).cloned().ok_or_else(|| {
            TaskError::Provenance(format!(
                "Cargo.lock has no checksum for {} {} from {source}",
                package.name, package.version
            ))
        })?;
        let license_expression = package
            .license
            .clone()
            .filter(|license| !license.trim().is_empty())
            .unwrap_or_else(|| "UNKNOWN".to_owned());
        let license_files = packaged_license_files(package)?;
        let mut known_limitations = vec![
            "Declared license metadata and packaged texts are inventory evidence, not legal review.".to_owned(),
            "The original package-download time is unavailable; retrieved_at records when the local locked metadata and package cache were observed.".to_owned(),
            "Copyright-holder enumeration has not been independently reviewed.".to_owned(),
        ];
        if license_files.is_empty() {
            known_limitations.push(
                "No root license, copying, notice, unlicense, or copyright file was present in the cached crate package; retain canonical upstream notices before distribution.".to_owned(),
            );
        }
        let dependency_roles = direct_roles
            .get(&package.id)
            .map(|roles| roles.iter().cloned().collect())
            .unwrap_or_else(|| vec!["transitive".to_owned()]);
        records.push(ProvenanceRecord {
            id: format!(
                "cargo-crates-io:{}@{}",
                package.name, package.version
            ),
            name: package.name.clone(),
            kind: "code".to_owned(),
            version: package.version.clone(),
            source: format!(
                "https://crates.io/crates/{}/{}",
                package.name, package.version
            ),
            retrieved_at: observed_at_utc.to_owned(),
            license_expression: license_expression.clone(),
            license_files,
            copyright_holders: Vec::new(),
            patent_or_fto_notes: "No dependency-specific patent/FTO review has been performed; no scientific method is imported by this package inventory decision.".to_owned(),
            model_weight_terms: String::new(),
            data_terms: String::new(),
            redistribution_allowed: if license_expression == "UNKNOWN" {
                "unknown".to_owned()
            } else {
                "conditional".to_owned()
            },
            attribution_required: "Comply with a permitted branch of the declared license expression and retain applicable notices; final notice-bundle review is pending.".to_owned(),
            citation: String::new(),
            integration_mode: "linked".to_owned(),
            clean_room_record: None,
            region_and_instruments: String::new(),
            generated_method: "cargo metadata --format-version 1 --locked; SHA-256 over packaged root license/notice files".to_owned(),
            reviewer: "automated extraction; maintainer/legal review pending".to_owned(),
            review_date: String::new(),
            known_limitations,
            canonical_repository: package.repository.clone(),
            package_source: Some(source.to_owned()),
            package_checksum_sha256: Some(package_checksum_sha256),
            dependency_roles,
        });
    }
    Ok(records)
}

fn python_registry_packages(lock: &UvLock) -> Result<Vec<&UvLockPackage>, TaskError> {
    if lock.version != 1 || lock.revision != 3 {
        return Err(TaskError::Provenance(format!(
            "unsupported {PYTHON_LOCK_PATH} format: version {}, revision {}",
            lock.version, lock.revision
        )));
    }
    if lock.requires_python != ">=3.12" {
        return Err(TaskError::Provenance(format!(
            "unexpected {PYTHON_LOCK_PATH} requires-python `{}`",
            lock.requires_python
        )));
    }
    if lock.package.len() > MAX_PYTHON_LOCK_PACKAGES {
        return Err(TaskError::Provenance(format!(
            "{PYTHON_LOCK_PATH} contains {} packages; the bounded maximum is {MAX_PYTHON_LOCK_PACKAGES}",
            lock.package.len()
        )));
    }

    let mut editable_workspace_packages = 0_usize;
    let mut registry = Vec::new();
    for package in &lock.package {
        match (
            package.source.registry.as_deref(),
            package.source.editable.as_deref(),
        ) {
            (None, Some(".")) if package.name == "eew-reference" => {
                editable_workspace_packages += 1;
                if package.sdist.is_some() || !package.wheels.is_empty() {
                    return Err(TaskError::Provenance(
                        "the editable eew-reference package must not declare distribution archives"
                            .to_owned(),
                    ));
                }
                continue;
            }
            (Some(PYPI_REGISTRY), None) => {}
            (registry, editable) => {
                return Err(TaskError::Provenance(format!(
                    "{PYTHON_LOCK_PATH} package `{}` has unsupported source registry={registry:?}, editable={editable:?}",
                    package.name
                )));
            }
        }

        let normalized_name = normalize_python_package_name(&package.name)?;
        if normalized_name != package.name {
            return Err(TaskError::Provenance(format!(
                "{PYTHON_LOCK_PATH} package name `{}` is not normalized as `{normalized_name}`",
                package.name
            )));
        }
        if package.version.trim().is_empty() {
            return Err(TaskError::Provenance(format!(
                "{PYTHON_LOCK_PATH} package `{}` has an empty version",
                package.name
            )));
        }
        registry.push(package);
    }
    if editable_workspace_packages != 1 {
        return Err(TaskError::Provenance(format!(
            "{PYTHON_LOCK_PATH} must contain exactly one editable eew-reference package; found {editable_workspace_packages}"
        )));
    }
    Ok(registry)
}

fn python_records(
    lock: &UvLock,
    observed_at_utc: &str,
) -> Result<Vec<ProvenanceRecord>, TaskError> {
    let mut records = Vec::new();
    for package in python_registry_packages(lock)? {
        let sdist = package.source_distribution()?;
        let record_id = format!("python-pypi:{}@{}", package.name, package.version);
        let checksum = sdist.validated_sha256(&record_id, "source distribution")?;

        records.push(ProvenanceRecord {
            id: record_id,
            name: package.name.clone(),
            kind: "code".to_owned(),
            version: package.version.clone(),
            source: format!(
                "https://pypi.org/project/{}/{}/",
                package.name, package.version
            ),
            retrieved_at: observed_at_utc.to_owned(),
            license_expression: "UNKNOWN".to_owned(),
            license_files: Vec::new(),
            copyright_holders: Vec::new(),
            patent_or_fto_notes: "No dependency-specific patent/FTO review has been performed; the package is confined to the non-authoritative Python reference environment.".to_owned(),
            model_weight_terms: String::new(),
            data_terms: String::new(),
            redistribution_allowed: "unknown".to_owned(),
            attribution_required: "Obtain and review upstream license and notice material before redistribution; uv.lock does not provide a trustworthy license expression.".to_owned(),
            citation: String::new(),
            integration_mode: "linked".to_owned(),
            clean_room_record: None,
            region_and_instruments: String::new(),
            generated_method: format!(
                "parsed uv lock format version {}, revision {}; exact source-distribution SHA-256 retained",
                lock.version, lock.revision
            ),
            reviewer: "automated extraction; maintainer/legal review pending".to_owned(),
            review_date: String::new(),
            known_limitations: vec![
                "uv.lock does not carry a trustworthy package license expression or packaged license-text digest; license status remains UNKNOWN until separately reviewed.".to_owned(),
                "The record binds the source distribution while the complete uv.lock source-evidence digest also binds every platform wheel selected by the resolver.".to_owned(),
                "The original package-download time is unavailable; retrieved_at records when the exact lock was inventoried.".to_owned(),
            ],
            canonical_repository: None,
            package_source: Some(sdist.url.clone()),
            package_checksum_sha256: Some(checksum.to_owned()),
            dependency_roles: vec!["python-locked-reference-environment".to_owned()],
        });
    }

    Ok(records)
}

fn normalize_python_package_name(name: &str) -> Result<String, TaskError> {
    let mut normalized = String::with_capacity(name.len());
    let mut previous_was_separator = false;
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() {
            normalized.push(char::from(byte.to_ascii_lowercase()));
            previous_was_separator = false;
        } else if matches!(byte, b'-' | b'_' | b'.') {
            if normalized.is_empty() || previous_was_separator {
                continue;
            }
            normalized.push('-');
            previous_was_separator = true;
        } else {
            return Err(TaskError::Provenance(format!(
                "{PYTHON_LOCK_PATH} package name `{name}` contains an unsupported character"
            )));
        }
    }
    if normalized.ends_with('-') {
        normalized.pop();
    }
    if normalized.is_empty() {
        return Err(TaskError::Provenance(format!(
            "{PYTHON_LOCK_PATH} contains an empty package name"
        )));
    }
    Ok(normalized)
}

fn direct_dependency_roles(metadata: &CargoMetadata) -> BTreeMap<String, BTreeSet<String>> {
    let workspace_members: BTreeSet<&str> = metadata
        .workspace_members
        .iter()
        .map(String::as_str)
        .collect();
    let mut roles = BTreeMap::<String, BTreeSet<String>>::new();
    let Some(resolve) = &metadata.resolve else {
        return roles;
    };
    for node in resolve
        .nodes
        .iter()
        .filter(|node| workspace_members.contains(node.id.as_str()))
    {
        for dependency in &node.deps {
            let entry = roles.entry(dependency.pkg.clone()).or_default();
            for dependency_kind in &dependency.dep_kinds {
                let role = match dependency_kind.kind.as_deref() {
                    None => "direct-runtime",
                    Some("dev") => "direct-development",
                    Some("build") => "direct-build",
                    Some(other) => other,
                };
                entry.insert(role.to_owned());
            }
        }
    }
    roles
}

fn packaged_license_files(package: &CargoPackage) -> Result<Vec<LicenseFile>, TaskError> {
    let package_directory = package.manifest_path.parent().ok_or_else(|| {
        TaskError::Provenance(format!(
            "manifest has no parent for {} {}",
            package.name, package.version
        ))
    })?;
    let mut paths = BTreeSet::new();
    if let Some(explicit_license_file) = &package.license_file {
        let explicit_path = if explicit_license_file.is_absolute() {
            explicit_license_file.clone()
        } else {
            package_directory.join(explicit_license_file)
        };
        if !explicit_path.is_file() {
            return Err(TaskError::Provenance(format!(
                "declared license file is missing for {} {}: {}",
                package.name,
                package.version,
                explicit_path.display()
            )));
        }
        paths.insert(explicit_path);
    }
    for entry in fs::read_dir(package_directory).map_err(|source| {
        TaskError::Provenance(format!(
            "could not inspect packaged licenses for {} {}: {source}",
            package.name, package.version
        ))
    })? {
        let entry = entry.map_err(|source| {
            TaskError::Provenance(format!(
                "could not read packaged-license entry for {} {}: {source}",
                package.name, package.version
            ))
        })?;
        let file_type = entry.file_type().map_err(|source| {
            TaskError::Provenance(format!(
                "could not inspect packaged-license entry for {} {}: {source}",
                package.name, package.version
            ))
        })?;
        if file_type.is_file() && is_license_file_name(&entry.file_name()) {
            paths.insert(entry.path());
        }
    }
    paths
        .into_iter()
        .map(|path| {
            let file_name = path.file_name().ok_or_else(|| {
                TaskError::Provenance(format!("license path has no file name: {}", path.display()))
            })?;
            Ok(LicenseFile {
                path: format!(
                    "cargo-registry://{}@{}/{}",
                    package.name,
                    package.version,
                    file_name.to_string_lossy()
                ),
                sha256: sha256_file(&path)?,
            })
        })
        .collect()
}

fn is_license_file_name(name: &OsStr) -> bool {
    let lowercase = name.to_string_lossy().to_ascii_lowercase();
    [
        "license",
        "licence",
        "copying",
        "notice",
        "unlicense",
        "copyright",
    ]
    .iter()
    .any(|prefix| lowercase.starts_with(prefix))
}

fn workspace_components(
    root: &Path,
    metadata: &CargoMetadata,
) -> Result<Vec<WorkspaceComponent>, TaskError> {
    let workspace_members: BTreeSet<&str> = metadata
        .workspace_members
        .iter()
        .map(String::as_str)
        .collect();
    let mut components = Vec::new();
    for package in metadata
        .packages
        .iter()
        .filter(|package| workspace_members.contains(package.id.as_str()))
    {
        let manifest = package.manifest_path.strip_prefix(root).map_err(|source| {
            TaskError::Provenance(format!(
                "workspace manifest {} is outside repository root: {source}",
                package.manifest_path.display()
            ))
        })?;
        components.push(WorkspaceComponent {
            id: format!("workspace:{}", package.name),
            name: package.name.clone(),
            version: package.version.clone(),
            manifest_path: slash_path(manifest),
            description: package.description.clone().unwrap_or_default(),
            license_expression: package
                .license
                .clone()
                .unwrap_or_else(|| "UNKNOWN".to_owned()),
            publish_allowed: false,
            distribution_status: "GPL-3.0-only; package publication remains disabled pending reviewed release provenance, notices/SBOM, security, and legal approval".to_owned(),
        });
    }
    components.sort_by(|left, right| left.id.cmp(&right.id));
    Ok(components)
}

fn slash_path(path: &Path) -> String {
    path.components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

fn validate_records(records: &[ProvenanceRecord]) -> Result<(), TaskError> {
    let mut ids = BTreeSet::new();
    for record in records {
        if !ids.insert(record.id.as_str()) {
            return Err(TaskError::Provenance(format!(
                "duplicate provenance record id `{}`",
                record.id
            )));
        }
        for (field, value) in [
            ("id", record.id.as_str()),
            ("name", record.name.as_str()),
            ("version", record.version.as_str()),
            ("source", record.source.as_str()),
            ("retrieved_at", record.retrieved_at.as_str()),
            ("license_expression", record.license_expression.as_str()),
            ("patent_or_fto_notes", record.patent_or_fto_notes.as_str()),
            ("attribution_required", record.attribution_required.as_str()),
            ("generated_method", record.generated_method.as_str()),
            ("reviewer", record.reviewer.as_str()),
        ] {
            if value.trim().is_empty() {
                return Err(TaskError::Provenance(format!(
                    "provenance record `{}` has an empty required field `{field}`",
                    record.id
                )));
            }
        }
        OffsetDateTime::parse(&record.retrieved_at, &Rfc3339).map_err(|source| {
            TaskError::Provenance(format!(
                "provenance record `{}` has invalid retrieved_at: {source}",
                record.id
            ))
        })?;
        if ![
            "code",
            "model",
            "weights",
            "dataset",
            "provider",
            "coefficient",
            "standard",
            "generated",
        ]
        .contains(&record.kind.as_str())
        {
            return Err(TaskError::Provenance(format!(
                "provenance record `{}` has unsupported kind `{}`",
                record.id, record.kind
            )));
        }
        if !["yes", "no", "conditional", "unknown"]
            .contains(&record.redistribution_allowed.as_str())
        {
            return Err(TaskError::Provenance(format!(
                "provenance record `{}` has unsupported redistribution verdict `{}`",
                record.id, record.redistribution_allowed
            )));
        }
        if ![
            "copied",
            "linked",
            "ffi",
            "subprocess",
            "api",
            "reimplemented",
            "reference-only",
        ]
        .contains(&record.integration_mode.as_str())
        {
            return Err(TaskError::Provenance(format!(
                "provenance record `{}` has unsupported integration mode `{}`",
                record.id, record.integration_mode
            )));
        }
        for license_file in &record.license_files {
            validate_sha256(
                &record.id,
                &format!("license_files[{}].sha256", license_file.path),
                &license_file.sha256,
            )?;
        }
        if let Some(checksum) = &record.package_checksum_sha256 {
            validate_sha256(&record.id, "package_checksum_sha256", checksum)?;
        }
    }
    Ok(())
}

fn validate_sha256(record_id: &str, field: &str, value: &str) -> Result<(), TaskError> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(TaskError::Provenance(format!(
            "provenance record `{record_id}` has invalid lowercase SHA-256 in `{field}`"
        )));
    }
    Ok(())
}

fn sha256_file(path: &Path) -> Result<String, TaskError> {
    let mut file = File::open(path).map_err(|source| {
        TaskError::Provenance(format!(
            "could not open {} for hashing: {source}",
            path.display()
        ))
    })?;
    let mut digest = Sha256::new();
    let mut buffer = [0_u8; 8192];
    loop {
        let count = file.read(&mut buffer).map_err(|source| {
            TaskError::Provenance(format!("could not hash {}: {source}", path.display()))
        })?;
        if count == 0 {
            break;
        }
        digest.update(&buffer[..count]);
    }
    Ok(hex::encode(digest.finalize()))
}

fn sha256_canonical_lf_file(path: &Path) -> Result<String, TaskError> {
    let bytes = fs::read(path).map_err(|source| {
        TaskError::Provenance(format!(
            "could not read {} for canonical text hashing: {source}",
            path.display()
        ))
    })?;
    Ok(sha256_canonical_lf_bytes(&bytes))
}

fn sha256_canonical_lf_bytes(bytes: &[u8]) -> String {
    let mut digest = Sha256::new();
    let mut cursor = 0;
    while cursor < bytes.len() {
        if bytes[cursor] == b'\r' && bytes.get(cursor + 1) == Some(&b'\n') {
            digest.update(b"\n");
            cursor += 2;
        } else {
            digest.update([bytes[cursor]]);
            cursor += 1;
        }
    }
    hex::encode(digest.finalize())
}

fn sha256_bytes(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn write_sbom_new(path: &Path, sbom: &serde_json::Value) -> Result<(), TaskError> {
    let format_error = TaskError::Provenance;
    let parent = path
        .parent()
        .ok_or_else(|| format_error("SBOM output must be a file".to_owned()))?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)
        .map_err(|source| format_error(format!("could not stage {}: {source}", path.display())))?;
    serde_json::to_writer_pretty(&mut temp, sbom)
        .map_err(|source| format_error(format!("could not encode SBOM: {source}")))?;
    temp.write_all(b"\n")
        .and_then(|()| temp.as_file().sync_all())
        .map_err(|source| format_error(format!("could not write {}: {source}", path.display())))?;
    temp.persist_noclobber(path).map_err(|source| {
        format_error(format!(
            "could not create SBOM {}: {source}",
            path.display()
        ))
    })?;
    Ok(())
}

fn write_new_atomically(path: &Path, contents: &[u8]) -> Result<(), TaskError> {
    if path.exists() {
        return Err(TaskError::Provenance(format!(
            "refusing to replace existing immutable provenance report {}",
            path.display()
        )));
    }
    let file_name = path.file_name().ok_or_else(|| {
        TaskError::Provenance(format!("output path has no file name: {}", path.display()))
    })?;
    let mut temporary_name = file_name.to_os_string();
    temporary_name.push(".tmp");
    let temporary_path = path.with_file_name(temporary_name);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary_path)
        .map_err(|source| {
            TaskError::Provenance(format!(
                "could not create temporary report {}: {source}",
                temporary_path.display()
            ))
        })?;
    file.write_all(contents).map_err(|source| {
        TaskError::Provenance(format!(
            "could not write temporary report {}: {source}",
            temporary_path.display()
        ))
    })?;
    file.sync_all().map_err(|source| {
        TaskError::Provenance(format!(
            "could not sync temporary report {}: {source}",
            temporary_path.display()
        ))
    })?;
    drop(file);
    fs::rename(&temporary_path, path).map_err(|source| {
        TaskError::Provenance(format!(
            "could not finalize provenance report {}: {source}; temporary file remains at {}",
            path.display(),
            temporary_path.display()
        ))
    })?;
    Ok(())
}

#[derive(Debug, Deserialize)]
struct CargoMetadata {
    packages: Vec<CargoPackage>,
    workspace_members: Vec<String>,
    workspace_root: PathBuf,
    resolve: Option<CargoResolve>,
}

#[derive(Debug, Deserialize)]
struct CargoPackage {
    name: String,
    version: String,
    id: String,
    source: Option<String>,
    license: Option<String>,
    license_file: Option<PathBuf>,
    manifest_path: PathBuf,
    repository: Option<String>,
    description: Option<String>,
    #[serde(default)]
    targets: Vec<CargoTarget>,
}

#[derive(Debug, Deserialize)]
struct CargoTarget {
    kind: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct CargoResolve {
    nodes: Vec<CargoNode>,
}

#[derive(Debug, Deserialize)]
struct CargoNode {
    id: String,
    deps: Vec<CargoNodeDependency>,
}

#[derive(Debug, Deserialize)]
struct CargoNodeDependency {
    pkg: String,
    dep_kinds: Vec<CargoDependencyKind>,
}

#[derive(Debug, Deserialize)]
struct CargoDependencyKind {
    kind: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CargoLock {
    package: Vec<CargoLockPackage>,
}

impl CargoLock {
    fn parse(bytes: &[u8]) -> Result<Self, TaskError> {
        let text = std::str::from_utf8(bytes).map_err(|source| {
            TaskError::Provenance(format!("Cargo.lock is not valid UTF-8: {source}"))
        })?;
        toml::from_str(text).map_err(|source| {
            TaskError::Provenance(format!("could not parse Cargo.lock: {source}"))
        })
    }

    fn checksums(self) -> Result<BTreeMap<LockPackageKey, String>, TaskError> {
        let mut checksums = BTreeMap::new();
        for package in self.package {
            let (Some(source), Some(checksum)) = (package.source, package.checksum) else {
                continue;
            };
            let key = LockPackageKey {
                name: package.name,
                version: package.version,
                source,
            };
            if checksums.insert(key.clone(), checksum).is_some() {
                return Err(TaskError::Provenance(format!(
                    "Cargo.lock contains duplicate package checksum for {} {} from {}",
                    key.name, key.version, key.source
                )));
            }
        }
        Ok(checksums)
    }
}

#[derive(Debug, Deserialize)]
struct CargoLockPackage {
    name: String,
    version: String,
    source: Option<String>,
    checksum: Option<String>,
}

#[derive(Debug, Deserialize)]
struct UvLock {
    version: u32,
    revision: u32,
    #[serde(rename = "requires-python")]
    requires_python: String,
    package: Vec<UvLockPackage>,
}

impl UvLock {
    fn parse(bytes: &[u8]) -> Result<Self, TaskError> {
        let text = std::str::from_utf8(bytes).map_err(|source| {
            TaskError::Provenance(format!("{PYTHON_LOCK_PATH} is not valid UTF-8: {source}"))
        })?;
        toml::from_str(text).map_err(|source| {
            TaskError::Provenance(format!("could not parse {PYTHON_LOCK_PATH}: {source}"))
        })
    }
}

#[derive(Debug, Deserialize)]
struct UvLockPackage {
    name: String,
    version: String,
    source: UvLockSource,
    sdist: Option<UvArtifact>,
    #[serde(default)]
    wheels: Vec<UvArtifact>,
}

impl UvLockPackage {
    fn source_distribution(&self) -> Result<&UvArtifact, TaskError> {
        self.sdist.as_ref().ok_or_else(|| {
            TaskError::Provenance(format!(
                "{PYTHON_LOCK_PATH} package `{}@{}` has no source distribution",
                self.name, self.version
            ))
        })
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct UvLockSource {
    registry: Option<String>,
    editable: Option<String>,
}

#[derive(Debug, Deserialize)]
struct UvArtifact {
    url: String,
    hash: String,
    size: u64,
}

impl UvArtifact {
    fn validated_sha256(&self, package: &str, kind: &str) -> Result<&str, TaskError> {
        if !self.url.starts_with(PYPI_FILE_PREFIX) || self.url.len() == PYPI_FILE_PREFIX.len() {
            return Err(TaskError::Provenance(format!(
                "{PYTHON_LOCK_PATH} package `{package}` has unsupported {kind} URL `{}`",
                self.url
            )));
        }
        if self.size == 0 || self.size > MAX_PYTHON_ARTIFACT_SIZE_BYTES {
            return Err(TaskError::Provenance(format!(
                "{PYTHON_LOCK_PATH} package `{package}` has invalid {kind} size {}",
                self.size
            )));
        }
        let checksum = self.hash.strip_prefix("sha256:").ok_or_else(|| {
            TaskError::Provenance(format!(
                "{PYTHON_LOCK_PATH} package `{package}` has a non-SHA-256 {kind} hash"
            ))
        })?;
        validate_sha256(package, kind, checksum)?;
        Ok(checksum)
    }
}

#[derive(Debug, Clone, Eq, Ord, PartialEq, PartialOrd)]
struct LockPackageKey {
    name: String,
    version: String,
    source: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CuratedRecords {
    schema_version: String,
    records: Vec<ProvenanceRecord>,
}

#[derive(Debug, Serialize)]
struct Inventory {
    schema_version: String,
    generated_at_utc: String,
    generator: String,
    inventory_scope: String,
    source_evidence: SourceEvidence,
    summary: InventorySummary,
    workspace_components: Vec<WorkspaceComponent>,
    absence_assertions: AbsenceAssertions,
    distribution_status: String,
    records: Vec<ProvenanceRecord>,
}

#[derive(Debug, Serialize)]
struct SourceEvidence {
    cargo_lock: FileEvidence,
    python_lock: FileEvidence,
    curated_records: FileEvidence,
}

#[derive(Debug, Serialize)]
struct FileEvidence {
    path: String,
    sha256: String,
}

#[derive(Debug, Serialize)]
struct InventorySummary {
    workspace_component_count: usize,
    cargo_package_count: usize,
    python_package_count: usize,
    curated_record_count: usize,
    internal_reference_record_count: usize,
    total_provenance_record_count: usize,
}

#[derive(Debug, Serialize)]
struct WorkspaceComponent {
    id: String,
    name: String,
    version: String,
    manifest_path: String,
    description: String,
    license_expression: String,
    publish_allowed: bool,
    distribution_status: String,
}

#[derive(Debug, Serialize)]
struct AbsenceAssertions {
    scientific_models: String,
    model_weights: String,
    external_datasets: String,
    scientific_coefficients: String,
    scientific_patent_scope: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ProvenanceRecord {
    id: String,
    name: String,
    kind: String,
    version: String,
    source: String,
    retrieved_at: String,
    license_expression: String,
    license_files: Vec<LicenseFile>,
    copyright_holders: Vec<String>,
    patent_or_fto_notes: String,
    model_weight_terms: String,
    data_terms: String,
    redistribution_allowed: String,
    attribution_required: String,
    citation: String,
    integration_mode: String,
    clean_room_record: Option<String>,
    region_and_instruments: String,
    generated_method: String,
    reviewer: String,
    review_date: String,
    known_limitations: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    canonical_repository: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    package_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    package_checksum_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    dependency_roles: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct LicenseFile {
    path: String,
    sha256: String,
}

#[cfg(test)]
mod tests {
    use super::{
        INVENTORY_SCOPE, LicenseFile, ProvenanceRecord, UvArtifact, UvLock, UvLockPackage,
        UvLockSource, is_license_file_name, python_records, sha256_bytes,
        sha256_canonical_lf_bytes, validate_records,
    };
    use std::collections::BTreeSet;
    use std::ffi::OsStr;

    #[test]
    fn recognizes_expected_license_file_names() {
        assert!(is_license_file_name(OsStr::new("LICENSE-APACHE")));
        assert!(is_license_file_name(OsStr::new("copying.md")));
        assert!(is_license_file_name(OsStr::new("NOTICE")));
        assert!(!is_license_file_name(OsStr::new("README.md")));
    }

    #[test]
    fn rejects_duplicate_record_identifiers() {
        let record = sample_record();
        let records = [record.clone(), record];
        assert!(validate_records(&records).is_err());
    }

    #[test]
    fn rejects_non_lowercase_sha256_values() {
        let mut record = sample_record();
        record.license_files.push(LicenseFile {
            path: "workspace://LICENSE".to_owned(),
            sha256: "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".to_owned(),
        });
        assert!(validate_records(&[record]).is_err());
    }

    #[test]
    fn canonical_text_hash_is_independent_of_crlf_checkout_style() {
        assert_eq!(
            sha256_canonical_lf_bytes(b"first\r\nsecond\r\n"),
            sha256_bytes(b"first\nsecond\n")
        );
    }

    #[test]
    fn inventory_scope_names_curated_external_records() {
        assert!(INVENTORY_SCOPE.contains("locked Rust and Python dependency graphs"));
        assert!(INVENTORY_SCOPE.contains("curated external dataset/model/provider records"));
        assert!(INVENTORY_SCOPE.contains("internal references"));
    }

    #[test]
    fn committed_uv_lock_produces_all_locked_registry_records() {
        let lock: UvLock = toml::from_str(include_str!("../../research/eew-reference/uv.lock"))
            .expect("committed uv.lock should parse");
        let records = python_records(&lock, "2026-08-26T00:00:00Z")
            .expect("committed uv.lock should satisfy provenance invariants");
        assert_eq!(records.len(), 35);
        assert_eq!(
            records
                .iter()
                .map(|record| record.id.as_str())
                .collect::<BTreeSet<_>>()
                .len(),
            records.len()
        );
        assert!(
            records
                .iter()
                .all(|record| record.dependency_roles == ["python-locked-reference-environment"])
        );
    }

    #[test]
    fn refuses_unsupported_python_lock_sources_and_artifacts() {
        let mut unsupported_registry = sample_uv_lock();
        unsupported_registry.package[0].source.registry =
            Some("https://example.invalid/simple".to_owned());
        assert!(python_records(&unsupported_registry, "2026-08-26T00:00:00Z").is_err());

        let mut missing_sdist = sample_uv_lock();
        missing_sdist.package[0].sdist = None;
        assert!(python_records(&missing_sdist, "2026-08-26T00:00:00Z").is_err());

        let mut invalid_hash = sample_uv_lock();
        invalid_hash.package[0]
            .sdist
            .as_mut()
            .expect("sample registry package has an sdist")
            .hash = "sha256:NOT-A-DIGEST".to_owned();
        assert!(python_records(&invalid_hash, "2026-08-26T00:00:00Z").is_err());
    }

    pub(super) fn sample_uv_lock() -> UvLock {
        UvLock {
            version: 1,
            revision: 3,
            requires_python: ">=3.12".to_owned(),
            package: vec![
                UvLockPackage {
                    name: "example-package".to_owned(),
                    version: "1.2.3".to_owned(),
                    source: UvLockSource {
                        registry: Some("https://pypi.org/simple".to_owned()),
                        editable: None,
                    },
                    sdist: Some(UvArtifact {
                        url: "https://files.pythonhosted.org/packages/aa/bb/example.tar.gz"
                            .to_owned(),
                        hash: format!("sha256:{}", "a".repeat(64)),
                        size: 42,
                    }),
                    wheels: Vec::new(),
                },
                UvLockPackage {
                    name: "eew-reference".to_owned(),
                    version: "0.1.0".to_owned(),
                    source: UvLockSource {
                        registry: None,
                        editable: Some(".".to_owned()),
                    },
                    sdist: None,
                    wheels: Vec::new(),
                },
            ],
        }
    }

    fn sample_record() -> ProvenanceRecord {
        ProvenanceRecord {
            id: "test:record".to_owned(),
            name: "test record".to_owned(),
            kind: "code".to_owned(),
            version: "1".to_owned(),
            source: "workspace://test".to_owned(),
            retrieved_at: "2026-08-12T20:00:00Z".to_owned(),
            license_expression: "UNKNOWN".to_owned(),
            license_files: Vec::new(),
            copyright_holders: Vec::new(),
            patent_or_fto_notes: "not reviewed".to_owned(),
            model_weight_terms: String::new(),
            data_terms: String::new(),
            redistribution_allowed: "unknown".to_owned(),
            attribution_required: "review required".to_owned(),
            citation: String::new(),
            integration_mode: "reference-only".to_owned(),
            clean_room_record: None,
            region_and_instruments: String::new(),
            generated_method: "test".to_owned(),
            reviewer: "test".to_owned(),
            review_date: String::new(),
            known_limitations: Vec::new(),
            canonical_repository: None,
            package_source: None,
            package_checksum_sha256: None,
            dependency_roles: Vec::new(),
        }
    }
}
