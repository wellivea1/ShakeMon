use std::{
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use eew_core::MAX_CONFIGURATION_BYTES;
use eew_domain::ContentHash;
use eew_protocol::{
    Sha256Hex,
    signed::{
        DevelopmentSigner,
        capture_grant::{Authorization, ProfilePin},
    },
};
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::{CommandStatus, read_bounded_file, write_output};

pub(super) fn run(
    json: bool,
    descriptor: &Path,
    connection: &str,
    ordinal: usize,
    profiles: &[PathBuf],
    signing_key: &Path,
    output: &Path,
) -> Result<CommandStatus> {
    let descriptor = read_bounded_file(descriptor, 1024 * 1024, "regional descriptor")?;
    let profiles = profiles
        .iter()
        .map(|path| {
            let path = std::path::absolute(path)?;
            let bytes = read_bounded_file(&path, MAX_CONFIGURATION_BYTES, "station profile")?;
            Ok(ProfilePin {
                path,
                sha256: digest(&bytes).to_hex(),
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let authorization = Authorization {
        descriptor_sha256: digest(&descriptor),
        connection: connection.to_owned(),
        ordinal,
        profiles,
    };
    let signer =
        DevelopmentSigner::from_pkcs8(&read_bounded_file(signing_key, 4096, "development key")?)?;
    let bytes = authorization.sign(&signer)?;
    let parent = output
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut staged =
        tempfile::NamedTempFile::new_in(parent).context("stage capture authorization")?;
    staged.write_all(&bytes)?;
    staged.as_file().sync_all()?;
    staged
        .persist_noclobber(output)
        .context("publish capture authorization without replacement")?;
    let sha256 = digest(&bytes);
    write_output(
        json,
        &json!({"authorization_sha256":sha256,"descriptor_sha256":authorization.descriptor_sha256,
            "connection":connection,"ordinal":ordinal,"profile_count":authorization.profiles.len()}),
        || format!("Published capture authorization for {connection} grant {ordinal} ({sha256})"),
    )?;
    Ok(CommandStatus::Success)
}

fn digest(bytes: &[u8]) -> Sha256Hex {
    Sha256Hex::from_content_hash(ContentHash::from_bytes(Sha256::digest(bytes).into()))
}
