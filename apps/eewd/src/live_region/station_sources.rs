//! Installed Southern California metadata. Waveforms continue to use the
//! selected EarthScope SeedLink connection whichever registry answers.
use std::{io::Read, path::Path, time::Duration};

use anyhow::{Context, Result, ensure};
use eew_core::{Clock, SystemClock};
use eew_domain::UtcTimestamp;
use eew_ingest::StationXmlAdmissionProfile;
use reqwest::{StatusCode, blocking::Client, redirect::Policy};

use super::{
    MAX_STATIONXML_BYTES, Metadata, Prepared, Region, metadata_target, write_with_rolling_root,
};

const SCEDC: &str = "service.scedc.caltech.edu";

#[derive(Debug, thiserror::Error)]
#[error("station response metadata unavailable: {0:#}")]
pub(super) struct Rejected(pub(super) anyhow::Error);

#[derive(Debug, thiserror::Error)]
#[error("station metadata connection failed: {0:#}")]
pub(super) struct Unreachable(anyhow::Error);

fn download(client: &Client, url: &str) -> Result<Vec<u8>> {
    let response = client
        .get(url)
        .header("Accept", "application/xml")
        .header("Accept-Encoding", "identity")
        .send()
        .map_err(|error| Unreachable(error.without_url().into()))?;
    if response.status() != StatusCode::OK {
        return Err(Rejected(anyhow::anyhow!("HTTP {}", response.status())).into());
    }
    let limit = MAX_STATIONXML_BYTES as u64;
    if response.content_length().is_some_and(|len| len > limit) {
        return Err(Rejected(anyhow::anyhow!(
            "response exceeds the StationXML size limit"
        ))
        .into());
    }
    let mut bytes = Vec::new();
    response
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| Unreachable(error.into()))?;
    if bytes.len() > MAX_STATIONXML_BYTES {
        return Err(Rejected(anyhow::anyhow!(
            "response exceeds the StationXML size limit"
        ))
        .into());
    }
    Ok(bytes)
}

pub(super) fn prepare(region: &Region, root: &Path, rolling: &Path, now: i64) -> Result<Prepared> {
    let client = Client::builder()
        .https_only(true)
        .redirect(Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(32))
        .user_agent(concat!("ShakeMon/", env!("CARGO_PKG_VERSION")))
        .build()
        .context("could not initialize the station metadata HTTPS client")?;
    prepare_with(region, root, rolling, now, |url| {
        let bytes = download(&client, url)?;
        let receipt = SystemClock::new().now()?.utc.utc().unix_nanos();
        Ok((bytes, receipt))
    })
}

fn prepare_with(
    region: &Region,
    root: &Path,
    rolling: &Path,
    now: i64,
    mut fetch: impl FnMut(&str) -> Result<(Vec<u8>, i64)>,
) -> Result<Prepared> {
    ensure!(
        region.id == super::SOUTHERN_CALIFORNIA.id,
        "no installed metadata sources for this region"
    );
    let date =
        eew_protocol::ProtocolTimestamp::from_utc(UtcTimestamp::from_unix_nanos(now)?).to_string();
    let target = metadata_target(
        region,
        date.get(..19).context("invalid station query timestamp")?,
    );
    let session = format!("shakemon-live-{now}");
    let mut rejected = false;
    let mut failures = Vec::new();
    for host in [region.metadata_host, SCEDC] {
        let url = format!("https://{host}{target}");
        let result = fetch(&url).and_then(|(bytes, receipt)| {
            let mut metadata = Metadata::primary(region, &bytes, receipt, &session, &url);
            if host == SCEDC {
                metadata.provider = "scedc-station";
                metadata.endpoint = "scedc-fdsnws-station-1";
                metadata.admission = StationXmlAdmissionProfile::ProviderAsciiLatin1V6;
            }
            write_with_rolling_root(region, root, rolling, &metadata)
        });
        match result {
            Ok(prepared) => return Ok(prepared),
            Err(err) if err.is::<Rejected>() || err.is::<Unreachable>() => {
                tracing::warn!(host, error = %err, "station metadata source unavailable");
                failures.push(format!("{host}: {err}"));
                rejected |= err.is::<Rejected>();
            }
            Err(local) => return Err(local),
        }
    }
    let detail = anyhow::anyhow!("{}", failures.join("; "));
    if rejected {
        Err(Rejected(detail).into())
    } else {
        Err(Unreachable(detail).into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live_region::SOUTHERN_CALIFORNIA;

    #[test]
    fn installed_sources_distinguish_exhausted_connections_from_unusable_documents() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("temporary-generation");
        for invalid_document in [false, true] {
            let mut calls = Vec::new();
            let result = prepare_with(&SOUTHERN_CALIFORNIA, &root, &root, 1, |url| {
                calls.push(url.to_owned());
                if invalid_document && calls.len() == 1 {
                    return Ok((b"invalid response".to_vec(), 1));
                }
                Err(Unreachable(anyhow::anyhow!("test connection refused")).into())
            })
            .err()
            .context("expected an unavailable feed")?;
            assert_eq!(calls.len(), 2);
            assert!(calls[0].starts_with("https://service.earthscope.org/"));
            assert!(calls[1].starts_with("https://service.scedc.caltech.edu/"));
            assert_eq!(result.is::<Rejected>(), invalid_document);
            assert_eq!(result.is::<Unreachable>(), !invalid_document);
            assert!(!root.exists());
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires a retained current SCEDC response-level StationXML document"]
    fn installed_fallback_pins_real_scedc_channels_under_their_own_source() -> Result<()> {
        let raw = std::fs::read(std::env::var("SHAKEMON_SCEDC_STATIONXML")?)?;
        let temp = tempfile::tempdir()?;
        let now = SystemClock::new().now()?.utc.utc().unix_nanos();
        let mut calls = 0;
        let p = prepare_with(
            &SOUTHERN_CALIFORNIA,
            temp.path(),
            &temp.path().join("rolling"),
            now,
            |_| {
                calls += 1;
                if calls == 1 {
                    return Err(Unreachable(anyhow::anyhow!("primary offline")).into());
                }
                Ok((raw.clone(), now))
            },
        )?;
        let descriptor: serde_json::Value = serde_json::from_slice(&std::fs::read(p.descriptor)?)?;
        let m = &descriptor["metadata"][0];
        assert_eq!(calls, 2);
        assert!(p.stations.contains(&"RPV".to_owned()));
        assert_eq!(m["provider_id"], "scedc-station");
        assert_eq!(m["sha256"], crate::live_region::sha256(&raw));
        assert_eq!(m["retrieved_at"], now);
        assert_eq!(
            std::fs::read(m["path"].as_str().context("metadata path missing")?)?,
            raw
        );
        Ok(())
    }
}
