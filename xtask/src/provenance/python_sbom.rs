use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs,
    path::Path,
    process::Command,
};

use serde_json::{Value, json};

use super::{
    PYTHON_LOCK_PATH, TaskError, UvLock, UvLockPackage, python_registry_packages, sha256_bytes,
    write_sbom_new,
};

const PROJECT: &str = "research/eew-reference";
const PYPROJECT: &str = "research/eew-reference/pyproject.toml";
const UV_VERSION: &str = "0.11.17";
const USAGE: &str = "usage: cargo xtask provenance python-sbom --output FILE";

pub(super) fn run(
    root: &Path,
    mut arguments: impl Iterator<Item = OsString>,
) -> Result<(), TaskError> {
    let (Some(flag), Some(output), None) = (arguments.next(), arguments.next(), arguments.next())
    else {
        return Err(error(USAGE));
    };
    if flag != "--output" {
        return Err(error(USAGE));
    }

    let lock_path = root.join(PYTHON_LOCK_PATH);
    let pyproject_path = root.join(PYPROJECT);
    let lock_bytes = read(&lock_path)?;
    let pyproject_bytes = read(&pyproject_path)?;
    let lock = UvLock::parse(&lock_bytes)?;
    let exported = Command::new("uv")
        .args([
            "--no-config",
            "export",
            "--offline",
            "--locked",
            "--all-extras",
            "--all-groups",
            "--project",
            ".",
            "--preview-features",
            "sbom-export",
            "--format",
            "cyclonedx1.5",
        ])
        .env("UV_PYTHON_DOWNLOADS", "never")
        .current_dir(root.join(PROJECT))
        .output()
        .map_err(|source| error(format!("could not start uv {UV_VERSION}: {source}")))?;
    if !exported.status.success() {
        return Err(error(format!(
            "locked uv export failed with {}: {}",
            exported.status,
            String::from_utf8_lossy(&exported.stderr).trim()
        )));
    }
    if read(&lock_path)? != lock_bytes || read(&pyproject_path)? != pyproject_bytes {
        return Err(error("Python source inputs changed during uv export"));
    }
    let bom = serde_json::from_slice(&exported.stdout)
        .map_err(|source| error(format!("invalid uv CycloneDX JSON: {source}")))?;
    let bom = bind_locked_inputs(bom, &lock, &lock_bytes, &pyproject_bytes)?;
    write_sbom_new(&root.join(output), &bom)
}

fn bind_locked_inputs(
    mut bom: Value,
    lock: &UvLock,
    lock_bytes: &[u8],
    pyproject_bytes: &[u8],
) -> Result<Value, TaskError> {
    if bom["bomFormat"] != "CycloneDX"
        || bom["specVersion"] != "1.5"
        || bom["metadata"]["tools"][0]["name"] != "uv"
        || bom["metadata"]["tools"][0]["version"] != UV_VERSION
    {
        return Err(error(format!(
            "expected a CycloneDX 1.5 export from pinned uv {UV_VERSION}"
        )));
    }
    let packages = python_registry_packages(lock)?;
    let editable = lock
        .package
        .iter()
        .find(|package| package.source.editable.is_some())
        .ok_or_else(|| error("missing editable eew-reference lock package"))?;
    if bom["metadata"]["component"]["name"] != editable.name
        || bom["metadata"]["component"]["version"] != editable.version
    {
        return Err(error(
            "uv export root differs from the editable lock package",
        ));
    }
    let mut locked = BTreeMap::new();
    for package in packages {
        let key = (package.name.clone(), package.version.clone());
        if locked.insert(key, package).is_some() {
            return Err(error(format!(
                "duplicate uv.lock package {}@{}",
                package.name, package.version
            )));
        }
    }
    let components = bom["components"]
        .as_array_mut()
        .ok_or_else(|| error("missing uv export components"))?;
    for component in components {
        let key = (
            component["name"].as_str().unwrap_or_default().to_owned(),
            component["version"].as_str().unwrap_or_default().to_owned(),
        );
        let package = locked.remove(&key).ok_or_else(|| {
            error(format!(
                "uv export component not present in uv.lock: {key:?}"
            ))
        })?;
        component["externalReferences"] = json!(distribution_references(package)?);
    }
    if let Some((key, _)) = locked.first_key_value() {
        return Err(error(format!(
            "uv.lock package missing from uv export: {key:?}"
        )));
    }

    // The pinned exporter generates a new UUID and timestamp on every run.
    if let Some(document) = bom.as_object_mut() {
        document.remove("serialNumber");
    }
    if let Some(metadata) = bom["metadata"].as_object_mut() {
        metadata.remove("timestamp");
    }
    bom["$schema"] = json!("http://cyclonedx.org/schema/bom-1.5.schema.json");
    bom["metadata"]["properties"] = json!([
        property("lockfile", PYTHON_LOCK_PATH),
        property("lockfile:sha256", &sha256_bytes(lock_bytes)),
        property("manifest", PYPROJECT),
        property("manifest:sha256", &sha256_bytes(pyproject_bytes)),
        property(
            "scope",
            "Locked offline research dependencies for all extras and groups. Distribution checksums are declared by uv.lock."
        ),
    ]);
    Ok(bom)
}

fn distribution_references(package: &UvLockPackage) -> Result<Vec<Value>, TaskError> {
    let id = format!("{}@{}", package.name, package.version);
    let mut seen = BTreeSet::new();
    std::iter::once((package.source_distribution()?, "source distribution"))
        .chain(package.wheels.iter().map(|artifact| (artifact, "wheel")))
        .map(|(artifact, kind)| {
            if !seen.insert(artifact.url.as_str()) {
                return Err(error(format!(
                    "duplicate distribution URL for {id}: {}",
                    artifact.url
                )));
            }
            let checksum = artifact.validated_sha256(&id, kind)?;
            Ok(json!({
                "type": "distribution",
                "url": artifact.url,
                "comment": format!("uv.lock {kind}"),
                "hashes": [{"alg": "SHA-256", "content": checksum}],
            }))
        })
        .collect()
}

fn property(name: &str, value: &str) -> Value {
    json!({"name": format!("shakemon:python:{name}"), "value": value})
}

fn read(path: &Path) -> Result<Vec<u8>, TaskError> {
    fs::read(path).map_err(|source| error(format!("could not read {}: {source}", path.display())))
}

fn error(message: impl Into<String>) -> TaskError {
    TaskError::Provenance(message.into())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use serde_json::{Value, json};

    use super::{UV_VERSION, bind_locked_inputs, property};
    use crate::provenance::{UvArtifact, sha256_bytes, tests::sample_uv_lock};

    fn example_bom(serial: &str, timestamp: &str) -> Value {
        json!({
            "bomFormat": "CycloneDX",
            "specVersion": "1.5",
            "version": 1,
            "serialNumber": serial,
            "metadata": {
                "timestamp": timestamp,
                "tools": [{"name": "uv", "version": UV_VERSION}],
                "component": {"type": "library", "name": "eew-reference", "version": "0.1.0"},
            },
            "components": [{"type": "library", "name": "example-package", "version": "1.2.3", "bom-ref": "example"}],
            "dependencies": [{"ref": "example", "dependsOn": []}],
        })
    }

    fn sample_wheel(hash: &str) -> UvArtifact {
        UvArtifact {
            url:
                "https://files.pythonhosted.org/packages/ab/example_package-1.2.3-py3-none-any.whl"
                    .to_owned(),
            hash: hash.to_owned(),
            size: 29,
        }
    }

    #[test]
    fn binds_original_inputs_and_archives_without_volatile_uv_fields() {
        let mut lock = sample_uv_lock();
        let checksum = "b".repeat(64);
        lock.package[0]
            .wheels
            .push(sample_wheel(&format!("sha256:{checksum}")));
        let first = example_bom("serial-a", "2026-11-20T00:00:00Z");
        let second = example_bom("serial-b", "2026-11-21T00:00:00Z");
        let graph = first["dependencies"].clone();
        let export =
            |bom| bind_locked_inputs(bom, &lock, b"lock bytes", b"manifest bytes").unwrap();
        let bom = export(first);
        assert_eq!(bom, export(second));
        assert_eq!(bom["dependencies"], graph);
        assert_eq!(
            bom["metadata"]["properties"].as_array().unwrap()[1],
            property("lockfile:sha256", &sha256_bytes(b"lock bytes")),
        );
        let refs = bom["components"][0]["externalReferences"]
            .as_array()
            .unwrap();
        assert_eq!(refs.len(), 2);
        assert_eq!(refs[0]["comment"], "uv.lock source distribution");
        assert_eq!(refs[1]["url"], lock.package[0].wheels[0].url);
        assert_eq!(refs[1]["hashes"][0]["content"], checksum);
    }

    #[test]
    fn refuses_missing_packages_unknown_exporters_and_invalid_wheel_digests() {
        let mut lock = sample_uv_lock();
        let mut missing = example_bom("id", "time");
        missing["components"] = json!([]);
        assert!(bind_locked_inputs(missing, &lock, b"lock", b"manifest").is_err());

        let mut wrong_exporter = example_bom("id", "time");
        wrong_exporter["metadata"]["tools"][0]["version"] = json!("0.12.0");
        assert!(bind_locked_inputs(wrong_exporter, &lock, b"lock", b"manifest").is_err());

        lock.package[0].wheels.push(sample_wheel("sha256:invalid"));
        let result = bind_locked_inputs(example_bom("id", "time"), &lock, b"lock", b"manifest");
        assert!(result.unwrap_err().to_string().contains("SHA-256"));
    }
}
