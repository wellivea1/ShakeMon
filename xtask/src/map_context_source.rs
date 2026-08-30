use std::{
    ffi::OsString,
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use eew_map_context::{
    AdmittedContextSourceInventory, ContextSourceAdmissionPolicy, ContextSourceArtifactInput,
    ContextSourceBuildIdentity, ContextSourceIdentity, ContextSourceLimits,
    HARD_MAX_SOURCE_INVENTORY_BYTES, VerifiedContextSourceSnapshot, admit_context_source_inventory,
    verify_context_source_artifacts,
};

use crate::TaskError;

pub(crate) const INVENTORY_PATH: &str =
    "assets/map-context/natural-earth-v5.1.2/source-inventory.json";
pub(crate) const PINNED_SOURCE_INVENTORY_BYTES: usize = 16 * 1024;
const SOURCE_SNAPSHOT_SHA256: &str =
    "5df79026a0156aa7fbef76eeaa920eb9f04d509d3b2b417499e5dc6de0d4e2ee";
const INVENTORY_SHA256: &str = "85fbf5ab8e96ddb2f49c9acce1dad8d35b7c9b1a59a52709ae22ce8042b67cf0";

pub(crate) fn run(
    root: &Path,
    mut arguments: impl Iterator<Item = OsString>,
) -> Result<(), TaskError> {
    let operation = arguments.next().ok_or_else(usage)?;
    match operation.to_string_lossy().as_ref() {
        "verify-natural-earth" => {
            let source_directory = parse_one_directory(&mut arguments, "--source-dir")?;
            verify_natural_earth(root, &source_directory)
        }
        "build-natural-earth" => {
            let (source_directory, output_directory) = parse_build_directories(&mut arguments)?;
            with_verified_natural_earth(root, &source_directory, |verified| {
                crate::map_context_package::build_natural_earth(root, &output_directory, verified)
            })
        }
        "verify-bundled-natural-earth" if arguments.next().is_none() => {
            crate::map_context_package::verify_bundled_natural_earth(root)
        }
        _ => Err(usage()),
    }
}

fn usage() -> TaskError {
    TaskError::MapContext(
        "usage: cargo xtask map-context <verify-natural-earth --source-dir DIR|build-natural-earth --source-dir DIR --output-dir DIR|verify-bundled-natural-earth>"
            .to_owned(),
    )
}

fn parse_one_directory(
    arguments: &mut impl Iterator<Item = OsString>,
    flag: &str,
) -> Result<PathBuf, TaskError> {
    let observed_flag = arguments.next().ok_or_else(usage)?;
    if observed_flag != flag {
        return Err(usage());
    }
    let directory = PathBuf::from(arguments.next().ok_or_else(usage)?);
    if arguments.next().is_some() {
        return Err(usage());
    }
    Ok(directory)
}

fn parse_build_directories(
    arguments: &mut impl Iterator<Item = OsString>,
) -> Result<(PathBuf, PathBuf), TaskError> {
    let mut source_directory = None;
    let mut output_directory = None;
    while let Some(argument) = arguments.next() {
        if argument == "--source-dir" && source_directory.is_none() {
            source_directory = Some(PathBuf::from(arguments.next().ok_or_else(usage)?));
        } else if argument == "--output-dir" && output_directory.is_none() {
            output_directory = Some(PathBuf::from(arguments.next().ok_or_else(usage)?));
        } else {
            return Err(usage());
        }
    }
    Ok((
        source_directory.ok_or_else(usage)?,
        output_directory.ok_or_else(usage)?,
    ))
}

fn pinned_policy() -> Result<ContextSourceAdmissionPolicy, TaskError> {
    let source = ContextSourceIdentity::new(
        "natural-earth-110m-v5.1.2",
        INVENTORY_SHA256,
        "natural-earth-vector",
        "v5.1.2",
        "f1890d9f152c896d250a77557a5751a93d494776",
        "LicenseRef-Natural-Earth-Public-Domain",
        SOURCE_SNAPSHOT_SHA256,
    )
    .map_err(|error| TaskError::MapContext(format!("invalid pinned source identity: {error}")))?;
    let build =
        ContextSourceBuildIdentity::new("eew.context.quantized-json", 1, "eew.context.muted", 1)
            .map_err(|error| {
                TaskError::MapContext(format!("invalid pinned build identity: {error}"))
            })?;
    let limits = ContextSourceLimits::new(
        PINNED_SOURCE_INVENTORY_BYTES,
        8,
        1024 * 1024,
        2 * 1024 * 1024,
    )
    .map_err(|error| TaskError::MapContext(format!("invalid source limits: {error}")))?;
    Ok(ContextSourceAdmissionPolicy::new(source, build, limits))
}

fn verify_natural_earth(root: &Path, source_directory: &Path) -> Result<(), TaskError> {
    with_verified_natural_earth(root, source_directory, |verified| {
        let rendered = serde_json::to_string_pretty(verified.receipt()).map_err(|source| {
            TaskError::MapContext(format!("could not serialize source verification: {source}"))
        })?;
        writeln!(io::stdout().lock(), "{rendered}")
            .map_err(|source| TaskError::Io("write map-context source verification", source))
    })
}

pub(crate) fn with_verified_natural_earth<T>(
    root: &Path,
    source_directory: &Path,
    action: impl FnOnce(&VerifiedContextSourceSnapshot<'_>) -> Result<T, TaskError>,
) -> Result<T, TaskError> {
    let inventory_path = root.join(INVENTORY_PATH);
    let metadata = fs::metadata(&inventory_path).map_err(|source| {
        TaskError::MapContext(format!(
            "could not inspect pinned source inventory: {source}"
        ))
    })?;
    if metadata.len()
        > u64::try_from(HARD_MAX_SOURCE_INVENTORY_BYTES).map_err(|_| {
            TaskError::MapContext("source-inventory hard limit does not fit u64".to_owned())
        })?
    {
        return Err(TaskError::MapContext(
            "pinned source inventory exceeds its hard pre-read limit".to_owned(),
        ));
    }
    let inventory_bytes = fs::read(&inventory_path).map_err(|source| {
        TaskError::MapContext(format!("could not read pinned source inventory: {source}"))
    })?;
    let admitted = admit_context_source_inventory(&inventory_bytes, &pinned_policy()?)
        .map_err(|error| TaskError::MapContext(format!("source inventory refused: {error}")))?;
    let owned = load_source_artifacts(&admitted, source_directory)?;
    let inputs = owned
        .iter()
        .map(|artifact| {
            ContextSourceArtifactInput::new(&artifact.id, &artifact.relative_path, &artifact.bytes)
        })
        .collect::<Vec<_>>();
    let verified = verify_context_source_artifacts(&admitted, &inputs)
        .map_err(|error| TaskError::MapContext(format!("source bytes refused: {error}")))?;
    action(&verified)
}

#[derive(Debug)]
struct OwnedSourceArtifact {
    id: String,
    relative_path: String,
    bytes: Vec<u8>,
}

fn load_source_artifacts(
    admitted: &AdmittedContextSourceInventory,
    source_directory: &Path,
) -> Result<Vec<OwnedSourceArtifact>, TaskError> {
    let root = fs::canonicalize(source_directory).map_err(|source| {
        TaskError::MapContext(format!("could not resolve source directory: {source}"))
    })?;
    if !root.is_dir() {
        return Err(TaskError::MapContext(
            "source directory is not a directory".to_owned(),
        ));
    }
    let mut loaded = Vec::with_capacity(admitted.inventory().artifacts.len());
    for artifact in &admitted.inventory().artifacts {
        let unresolved = root.join(&artifact.relative_path);
        let resolved = fs::canonicalize(&unresolved).map_err(|source| {
            TaskError::MapContext(format!(
                "could not resolve source artifact `{}`: {source}",
                artifact.id
            ))
        })?;
        if !resolved.starts_with(&root) {
            return Err(TaskError::MapContext(format!(
                "source artifact `{}` resolves outside the source directory",
                artifact.id
            )));
        }
        let file = fs::File::open(&resolved).map_err(|source| {
            TaskError::MapContext(format!(
                "could not open source artifact `{}`: {source}",
                artifact.id
            ))
        })?;
        let metadata = file.metadata().map_err(|source| {
            TaskError::MapContext(format!(
                "could not inspect source artifact `{}`: {source}",
                artifact.id
            ))
        })?;
        if !metadata.is_file() {
            return Err(TaskError::MapContext(format!(
                "source artifact `{}` is not a regular file",
                artifact.id
            )));
        }
        if metadata.len() != artifact.bytes {
            return Err(TaskError::MapContext(format!(
                "source artifact `{}` size mismatch before read: expected {}, observed {}",
                artifact.id,
                artifact.bytes,
                metadata.len()
            )));
        }
        let read_limit = artifact.bytes.checked_add(1).ok_or_else(|| {
            TaskError::MapContext(format!(
                "source artifact `{}` read bound overflow",
                artifact.id
            ))
        })?;
        let mut bytes = Vec::new();
        file.take(read_limit)
            .read_to_end(&mut bytes)
            .map_err(|source| {
                TaskError::MapContext(format!(
                    "could not read source artifact `{}`: {source}",
                    artifact.id
                ))
            })?;
        loaded.push(OwnedSourceArtifact {
            id: artifact.id.clone(),
            relative_path: artifact.relative_path.clone(),
            bytes,
        });
    }
    Ok(loaded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn committed_inventory_is_admitted_by_the_compiled_pin() {
        let root = super::super::workspace_root().expect("workspace root");
        let bytes = fs::read(root.join(INVENTORY_PATH)).expect("committed inventory");
        let admitted = admit_context_source_inventory(&bytes, &pinned_policy().expect("policy"))
            .expect("compiled pin and committed inventory must agree");
        assert_eq!(admitted.receipt().artifact_count, 6);
        assert_eq!(admitted.receipt().data_artifact_count, 5);
        assert_eq!(admitted.receipt().total_artifact_bytes, 825_432);
        assert!(!admitted.receipt().network_access);
    }

    #[test]
    fn source_directory_failure_does_not_fall_back_or_fetch() {
        let root = super::super::workspace_root().expect("workspace root");
        let bytes = fs::read(root.join(INVENTORY_PATH)).expect("committed inventory");
        let admitted = admit_context_source_inventory(&bytes, &pinned_policy().expect("policy"))
            .expect("inventory");
        let directory = tempfile::tempdir().expect("temporary source directory");
        let error = load_source_artifacts(&admitted, directory.path())
            .expect_err("missing source files must fail without a fetch");
        assert!(
            error
                .to_string()
                .contains("could not resolve source artifact")
        );
    }

    #[test]
    fn source_artifact_size_is_checked_before_content_is_read() {
        let root = super::super::workspace_root().expect("workspace root");
        let bytes = fs::read(root.join(INVENTORY_PATH)).expect("committed inventory");
        let admitted = admit_context_source_inventory(&bytes, &pinned_policy().expect("policy"))
            .expect("inventory");
        let directory = tempfile::tempdir().expect("temporary source directory");
        fs::write(directory.path().join("LICENSE.md"), b"wrong size")
            .expect("write synthetic wrong-size terms file");
        let error = load_source_artifacts(&admitted, directory.path())
            .expect_err("wrong size must fail before content verification");
        assert!(error.to_string().contains("size mismatch before read"));
    }
}
