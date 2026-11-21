use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use serde_json::{Value, json};

use super::{
    CargoLock, CargoMetadata, CargoPackage, TaskError, cargo_metadata, sha256_bytes, slash_path,
    validate_sha256,
};

const CRATES_IO: &str = "registry+https://github.com/rust-lang/crates.io-index";
const WORKSPACE_REF: &str = "shakemon:cargo-workspace";
const USAGE: &str =
    "usage: cargo xtask provenance cargo-sbom <root|fuzz|gis-format-spike> --output FILE";

pub(super) fn run(
    root: &Path,
    mut arguments: impl Iterator<Item = OsString>,
) -> Result<(), TaskError> {
    let (Some(workspace), Some(flag), Some(output), None) = (
        arguments.next(),
        arguments.next(),
        arguments.next(),
        arguments.next(),
    ) else {
        return Err(error(USAGE));
    };
    let directory = match workspace.to_str() {
        Some("root") => "",
        Some("fuzz") => "fuzz",
        Some("gis-format-spike") => "tools/gis-format-spike",
        _ => return Err(error(USAGE)),
    };
    if flag != "--output" {
        return Err(error(USAGE));
    }

    let root = canonicalize(root)?;
    let workspace = root.join(directory);
    let lock_path = workspace.join("Cargo.lock");
    let lock_bytes = read(&lock_path)?;
    let lock = CargoLock::parse(&lock_bytes)?;
    let metadata = cargo_metadata(&workspace, &["--offline", "--all-features"])?;
    if canonicalize(&metadata.workspace_root)? != workspace || read(&lock_path)? != lock_bytes {
        return Err(error(
            "Cargo metadata resolved a different workspace or lockfile",
        ));
    }
    let manifest = relative_path(&root, &workspace.join("Cargo.toml"))?;
    let lock_path = relative_path(&root, &lock_path)?;
    let sbom = cyclonedx(&root, &manifest, &lock_path, &lock_bytes, lock, &metadata)?;
    write_new(&root.join(output), &sbom)
}

fn cyclonedx(
    root: &Path,
    manifest: &str,
    lock_path: &str,
    lock_bytes: &[u8],
    lock: CargoLock,
    metadata: &CargoMetadata,
) -> Result<Value, TaskError> {
    let resolve = metadata
        .resolve
        .as_ref()
        .ok_or_else(|| error("Cargo metadata did not include a resolved dependency graph"))?;
    let mut locked_packages = BTreeMap::new();
    for package in &lock.package {
        let key = (
            package.name.as_str(),
            package.version.as_str(),
            package.source.as_deref(),
        );
        if locked_packages
            .insert(key, package.checksum.as_deref())
            .is_some()
        {
            return Err(error(format!("duplicate Cargo.lock package {key:?}")));
        }
    }

    let mut refs = BTreeMap::new();
    let mut components = BTreeMap::new();
    for package in &metadata.packages {
        let key = (
            package.name.as_str(),
            package.version.as_str(),
            package.source.as_deref(),
        );
        let checksum = locked_packages.remove(&key).ok_or_else(|| {
            error(format!(
                "Cargo metadata package missing from lockfile: {key:?}"
            ))
        })?;
        let (reference, component) = component(root, package, checksum)?;
        if refs
            .insert(package.id.as_str(), reference.clone())
            .is_some()
            || components.insert(reference, component).is_some()
        {
            return Err(error(format!("duplicate Cargo metadata package {key:?}")));
        }
    }
    if let Some((key, _)) = locked_packages.first_key_value() {
        return Err(error(format!(
            "locked package missing from Cargo metadata: {key:?}"
        )));
    }

    let reference_for = |id: &str| {
        refs.get(id).cloned().ok_or_else(|| {
            error("Cargo dependency graph refers to a package outside its inventory")
        })
    };
    let mut dependencies = BTreeMap::new();
    for node in &resolve.nodes {
        let children = node
            .deps
            .iter()
            .map(|dep| reference_for(&dep.pkg))
            .collect::<Result<BTreeSet<_>, _>>()?;
        if dependencies
            .insert(reference_for(&node.id)?, children)
            .is_some()
        {
            return Err(error("duplicate Cargo dependency graph node"));
        }
    }
    if dependencies.len() != components.len() || metadata.workspace_members.is_empty() {
        return Err(error(
            "Cargo dependency graph is missing nodes or workspace members",
        ));
    }
    let members = metadata
        .workspace_members
        .iter()
        .map(|id| reference_for(id))
        .collect::<Result<BTreeSet<_>, _>>()?;
    dependencies.insert(WORKSPACE_REF.to_owned(), members);

    Ok(json!({
        "$schema": "http://cyclonedx.org/schema/bom-1.6.schema.json",
        "bomFormat": "CycloneDX",
        "specVersion": "1.6",
        "version": 1,
        "metadata": {
            "tools": { "components": [{
                "type": "application",
                "name": "cargo xtask provenance cargo-sbom",
                "version": env!("CARGO_PKG_VERSION"),
            }] },
            "component": {
                "type": "application",
                "bom-ref": WORKSPACE_REF,
                "name": "ShakeMon Cargo workspace",
                "description": "Locked all-features Cargo source dependency graph, including build, development and platform-specific packages. Assess a built artifact separately.",
            },
            "properties": [
                property("workspace:manifest", manifest),
                property("workspace:lockfile", lock_path),
                property("workspace:lockfile:sha256", &sha256_bytes(lock_bytes)),
            ],
        },
        "components": components.into_values().collect::<Vec<_>>(),
        "dependencies": dependencies.into_iter()
            .map(|(reference, children)| json!({"ref": reference, "dependsOn": children}))
            .collect::<Vec<_>>(),
    }))
}

fn component(
    root: &Path,
    package: &CargoPackage,
    checksum: Option<&str>,
) -> Result<(String, Value), TaskError> {
    let mut item = json!({
        "type": "library",
        "name": package.name,
        "version": package.version,
    });
    let mut properties = Vec::new();
    let reference = match package.source.as_deref() {
        Some(CRATES_IO) => {
            let version = package.version.replace('+', "%2B");
            let purl = format!("pkg:cargo/{}@{version}", package.name);
            let checksum =
                checksum.ok_or_else(|| error(format!("missing crates.io checksum for {purl}")))?;
            validate_sha256(&purl, "Cargo.lock crate archive SHA-256", checksum)?;
            item["purl"] = json!(purl);
            item["hashes"] = json!([{ "alg": "SHA-256", "content": checksum }]);
            properties.push(property("source", CRATES_IO));
            purl
        }
        None => {
            let manifest = relative_path(root, &package.manifest_path)?;
            properties.push(property("path:manifest", &manifest));
            properties.push(property(
                "path:manifest:sha256",
                &sha256_bytes(&read(&package.manifest_path)?),
            ));
            if package
                .targets
                .iter()
                .any(|target| target.kind.iter().any(|kind| kind == "bin"))
            {
                item["type"] = json!("application");
            }
            format!("shakemon:local:{manifest}")
        }
        Some(source) => return Err(error(format!("unsupported Cargo source `{source}`"))),
    };
    item["bom-ref"] = json!(reference);
    if let Some(license) = package.license.as_deref().filter(|value| !value.is_empty()) {
        // Cargo treats the historical slash separator as SPDX OR.
        let expression = license
            .split('/')
            .map(str::trim)
            .collect::<Vec<_>>()
            .join(" OR ");
        if expression != license {
            properties.push(property("license:declared", license));
        }
        item["licenses"] = json!([{ "expression": expression, "acknowledgement": "declared" }]);
    }
    item["properties"] = json!(properties);
    Ok((reference, item))
}

fn property(name: &str, value: &str) -> Value {
    json!({ "name": format!("shakemon:cargo:{name}"), "value": value })
}

fn relative_path(root: &Path, path: &Path) -> Result<String, TaskError> {
    canonicalize(path)?
        .strip_prefix(root)
        .map(slash_path)
        .map_err(|_| error("Cargo source inputs must stay inside the ShakeMon source tree"))
}

fn canonicalize(path: &Path) -> Result<PathBuf, TaskError> {
    fs::canonicalize(path)
        .map_err(|source| error(format!("could not resolve {}: {source}", path.display())))
}

fn read(path: &Path) -> Result<Vec<u8>, TaskError> {
    fs::read(path).map_err(|source| error(format!("could not read {}: {source}", path.display())))
}

fn write_new(path: &Path, sbom: &Value) -> Result<(), TaskError> {
    let parent = path
        .parent()
        .ok_or_else(|| error("SBOM output must be a file"))?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)
        .map_err(|source| error(format!("could not stage {}: {source}", path.display())))?;
    serde_json::to_writer_pretty(&mut temp, sbom)
        .map_err(|source| error(format!("could not encode SBOM: {source}")))?;
    temp.write_all(b"\n")
        .and_then(|()| temp.as_file().sync_all())
        .map_err(|source| error(format!("could not write {}: {source}", path.display())))?;
    temp.persist_noclobber(path).map_err(|source| {
        error(format!(
            "could not create SBOM {}: {source}",
            path.display()
        ))
    })?;
    Ok(())
}

fn error(message: impl Into<String>) -> TaskError {
    TaskError::Provenance(message.into())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::{CRATES_IO, WORKSPACE_REF, canonicalize, cyclonedx, write_new};
    use crate::provenance::{CargoLock, CargoMetadata};
    use serde_json::json;
    use std::{fs, path::Path};

    const CHECKSUM: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const LOCAL: &str = "local";
    const REGISTRY: &str = "registry";
    const LOCAL_REF: &str = "shakemon:local:Cargo.toml";
    const REGISTRY_REF: &str = "pkg:cargo/example@1.0.0%2Bbuild";

    fn lock(checksum: &str) -> CargoLock {
        CargoLock::parse(
            format!(
                r#"
[[package]]
name = "local"
version = "0.1.0"

[[package]]
name = "example"
version = "1.0.0+build"
source = "{CRATES_IO}"
checksum = "{checksum}"
"#
            )
            .as_bytes(),
        )
        .unwrap()
    }

    fn metadata(root: &Path) -> CargoMetadata {
        serde_json::from_value(json!({
            "packages": [{
                "name": "local", "version": "0.1.0", "id": LOCAL,
                "manifest_path": root.join("Cargo.toml"),
            }, {
                "name": "example", "version": "1.0.0+build", "id": REGISTRY,
                "source": CRATES_IO, "license": "MIT/Apache-2.0",
                "manifest_path": root.join("absolute-crate-cache-path/Cargo.toml"),
            }],
            "workspace_members": [LOCAL],
            "workspace_root": root,
            "resolve": {"nodes": [
                {"id": LOCAL, "deps": [{"pkg": REGISTRY, "dep_kinds": [{"kind": "dev"}]}]},
                {"id": REGISTRY, "deps": []},
            ]},
        }))
        .unwrap()
    }

    #[test]
    fn retains_locks_graphs_and_relative_identities_in_stable_order() {
        let temp = tempfile::tempdir().unwrap();
        let root = canonicalize(temp.path()).unwrap();
        fs::write(root.join("Cargo.toml"), "").unwrap();
        let mut metadata = metadata(&root);
        let create = |metadata: &CargoMetadata| {
            cyclonedx(
                &root,
                "Cargo.toml",
                "Cargo.lock",
                b"lock",
                lock(CHECKSUM),
                metadata,
            )
            .unwrap()
        };
        let expected = create(&metadata);
        assert_eq!(expected["components"][0]["bom-ref"], REGISTRY_REF);
        assert_eq!(expected["components"][0]["hashes"][0]["content"], CHECKSUM);
        assert_eq!(
            expected["components"][0]["licenses"][0]["expression"],
            "MIT OR Apache-2.0"
        );
        assert_eq!(expected["components"][1]["bom-ref"], LOCAL_REF);
        assert_eq!(
            expected["dependencies"],
            json!([
                {"ref": REGISTRY_REF, "dependsOn": []},
                {"ref": WORKSPACE_REF, "dependsOn": [LOCAL_REF]},
                {"ref": LOCAL_REF, "dependsOn": [REGISTRY_REF]},
            ])
        );
        assert!(!expected.to_string().contains("absolute-crate-cache-path"));
        metadata.packages.reverse();
        metadata.resolve.as_mut().unwrap().nodes.reverse();
        assert_eq!(expected, create(&metadata));
    }

    #[test]
    fn refuses_inconsistent_metadata_and_invalid_registry_checksum() {
        let temp = tempfile::tempdir().unwrap();
        let root = canonicalize(temp.path()).unwrap();
        fs::write(root.join("Cargo.toml"), "").unwrap();
        let mut metadata = metadata(&root);
        let create = |metadata: &CargoMetadata, checksum| {
            cyclonedx(
                &root,
                "Cargo.toml",
                "Cargo.lock",
                b"lock",
                lock(checksum),
                metadata,
            )
        };
        assert!(
            create(&metadata, "not-a-checksum")
                .unwrap_err()
                .to_string()
                .contains("SHA-256")
        );
        metadata.packages.retain(|package| package.id != REGISTRY);
        assert!(
            create(&metadata, CHECKSUM)
                .unwrap_err()
                .to_string()
                .contains("locked package missing")
        );
    }

    #[test]
    fn preserves_an_existing_sbom() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("locked.cdx.json");
        let first = json!({"version": 1});
        write_new(&path, &first).unwrap();
        assert!(write_new(&path, &json!({"version": 2})).is_err());
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&fs::read(path).unwrap()).unwrap(),
            first
        );
    }
}
