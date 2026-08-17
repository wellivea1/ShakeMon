//! Validation for private corpus destinations.
//!
//! Source-dependent payloads must stay outside every Git worktree, not merely
//! outside a `.git` directory. Canonicalization also prevents a symlink from
//! making a path inside a repository appear external.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};

/// Validates and canonicalizes an existing private payload directory.
pub(crate) fn validate_private_payload_directory(path: &Path) -> Result<PathBuf> {
    let canonical = path
        .canonicalize()
        .with_context(|| format!("canonicalize private payload directory {}", path.display()))?;
    ensure!(
        canonical.is_dir(),
        "private payload destination is not a directory: {}",
        canonical.display()
    );

    if let Some(repository) = nearest_git_worktree(&canonical) {
        ensure!(
            false,
            "refusing to store source-dependent payloads inside Git worktree {}",
            repository.display()
        );
    }
    Ok(canonical)
}

fn nearest_git_worktree(path: &Path) -> Option<PathBuf> {
    path.ancestors()
        .find(|ancestor| ancestor.join(".git").exists())
        .map(Path::to_path_buf)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::validate_private_payload_directory;

    #[test]
    fn ordinary_external_directory_is_accepted() -> Result<(), Box<dyn std::error::Error>> {
        let temporary = TempDir::new()?;
        assert_eq!(
            validate_private_payload_directory(temporary.path())?,
            temporary.path().canonicalize()?
        );
        Ok(())
    }

    #[test]
    fn any_directory_inside_a_git_worktree_is_rejected() -> Result<(), Box<dyn std::error::Error>> {
        let temporary = TempDir::new()?;
        fs::create_dir(temporary.path().join(".git"))?;
        let payload = temporary.path().join("private").join("payloads");
        fs::create_dir_all(&payload)?;
        assert!(validate_private_payload_directory(&payload).is_err());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn symlink_into_a_git_worktree_is_rejected() -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::symlink;

        let repository = TempDir::new()?;
        fs::create_dir(repository.path().join(".git"))?;
        let payload = repository.path().join("payloads");
        fs::create_dir(&payload)?;

        let outside = TempDir::new()?;
        let link = outside.path().join("apparently-external");
        symlink(&payload, &link)?;
        assert!(validate_private_payload_directory(&link).is_err());
        Ok(())
    }
}
