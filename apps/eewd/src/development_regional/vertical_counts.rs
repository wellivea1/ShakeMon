//! Opt-in, capture-verified observations of the registered count detector.

use std::{collections::BTreeMap, sync::Arc};

use anyhow::{Context, Result, ensure};
use eew_backend::live_station::{
    count_window::{ClosedPrefix, CompletedBatch},
    vertical_counts::{
        CountAssembly, DEVELOPMENT_ADDITIONAL_SOURCES, MAX_REGISTERED_SOURCES, SOURCES, Station,
        Update,
    },
};
use eew_core::{
    Clock, DevelopmentSeedLinkFormat, NormalizedWaveformRecord, QUALIFIED_COUNT_PASC_SOURCE,
};
use eew_domain::UtcTimestamp;
use eew_ingest::{SeedLinkStationKey, WaveformSourceIdentity};
use eew_protocol::ProducerIdentity;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Selection {
    sources: Vec<SourceSelection>,
    assembly: CountAssembly,
}

#[derive(Deserialize, Serialize)]
#[serde(untagged, deny_unknown_fields)]
enum SourceSelection {
    Default(String),
    Configured {
        source: String,
        assembly: CountAssembly,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        pasc_correction_continuity: bool,
        /// Research-only: hold a Quiet detector across confirmed short-spike
        /// exclusions. Thresholds stay unselected; this is not a promoted mode.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        quiet_hold_across_spike_exclusion: bool,
    },
}

#[derive(Clone, Copy)]
pub(super) struct ResolvedSource {
    pub source: &'static str,
    assembly: CountAssembly,
    pasc_correction_continuity: bool,
    quiet_hold_across_spike_exclusion: bool,
}

impl Selection {
    pub fn resolve(
        &self,
        format: DevelopmentSeedLinkFormat,
    ) -> Result<BTreeMap<SeedLinkStationKey, ResolvedSource>> {
        ensure!(
            format == DevelopmentSeedLinkFormat::MiniSeed2,
            "regional registered vertical counts require MiniSEED 2"
        );
        ensure!(
            (1..=MAX_REGISTERED_SOURCES).contains(&self.sources.len()),
            "regional vertical count selection requires a bounded nonempty source list"
        );
        self.assembly.validate_verified_regional()?;
        let mut stations = BTreeMap::new();
        for selected in &self.sources {
            let (source, assembly, pasc_correction_continuity, quiet_hold_across_spike_exclusion) =
                match selected {
                    SourceSelection::Default(source) => (source, self.assembly, false, false),
                    SourceSelection::Configured {
                        source,
                        assembly,
                        pasc_correction_continuity,
                        quiet_hold_across_spike_exclusion,
                    } => (
                        source,
                        *assembly,
                        *pasc_correction_continuity,
                        *quiet_hold_across_spike_exclusion,
                    ),
                };
            assembly.validate_verified_regional()?;
            let registered = SOURCES
                .into_iter()
                .chain(DEVELOPMENT_ADDITIONAL_SOURCES)
                .find(|name| *name == source)
                .context("unregistered regional vertical count source")?;
            ensure!(
                !pasc_correction_continuity || registered == QUALIFIED_COUNT_PASC_SOURCE,
                "Blockette 1001 correction continuity requires the original PASC vertical"
            );
            let identity = WaveformSourceIdentity::from_fdsn_source_id(registered)?;
            let key = SeedLinkStationKey::new(identity.network(), identity.station())?;
            ensure!(
                stations
                    .insert(
                        key,
                        ResolvedSource {
                            source: registered,
                            assembly,
                            pasc_correction_continuity,
                            quiet_hold_across_spike_exclusion,
                        }
                    )
                    .is_none(),
                "duplicate regional vertical count station"
            );
        }
        Ok(stations)
    }
}

pub(super) fn check_subscription(source: &str, selectors: &[String]) -> Result<()> {
    let (_, wire) = source
        .split_once('_')
        .and_then(|(_, remainder)| remainder.split_once('_'))
        .context("regional vertical count source is malformed")?;
    ensure!(
        selectors
            .iter()
            .any(|selector| selector.strip_suffix(".2D") == Some(wire)),
        "registered regional vertical count source is absent from the selected subscription: {source}"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{DevelopmentSeedLinkFormat, QUALIFIED_COUNT_PASC_SOURCE, Selection};
    use std::sync::Arc;

    #[test]
    fn pasc_correction_is_explicit_and_cannot_select_gsc() -> anyhow::Result<()> {
        let assembly = serde_json::json!({"release":"deadline","maximum_wait_nanos":250_000_000});
        let resolve = |sources| -> anyhow::Result<_> {
            let selection: Selection = serde_json::from_value(serde_json::json!({
                "sources": sources, "assembly": assembly,
            }))?;
            selection.resolve(DevelopmentSeedLinkFormat::MiniSeed2)
        };
        let scope = resolve(serde_json::json!([QUALIFIED_COUNT_PASC_SOURCE]))?;
        assert!(
            !scope
                .values()
                .next()
                .ok_or(anyhow::anyhow!("missing source"))?
                .pasc_correction_continuity
        );
        let scope = resolve(serde_json::json!([{
            "source": QUALIFIED_COUNT_PASC_SOURCE, "assembly": assembly, "pasc_correction_continuity": true,
        }]))?;
        assert!(
            scope
                .values()
                .next()
                .ok_or(anyhow::anyhow!("missing source"))?
                .pasc_correction_continuity
        );
        assert!(resolve(serde_json::json!([{
            "source":"FDSN:CI_GSC__H_N_Z", "assembly": assembly, "pasc_correction_continuity": true,
        }])).is_err());
        Ok(())
    }

    #[test]
    fn additional_development_verticals_resolve_only_when_named() -> anyhow::Result<()> {
        use eew_backend::live_station::vertical_counts::{
            DEVELOPMENT_ADDITIONAL_SOURCES, SOURCES, Station,
        };
        let assembly = serde_json::json!({"release":"deadline","maximum_wait_nanos":250_000_000});
        let resolve = |sources| -> anyhow::Result<_> {
            let selection: Selection = serde_json::from_value(serde_json::json!({
                "sources": sources, "assembly": assembly,
            }))?;
            selection.resolve(DevelopmentSeedLinkFormat::MiniSeed2)
        };
        let all: Vec<_> = SOURCES
            .into_iter()
            .chain(DEVELOPMENT_ADDITIONAL_SOURCES)
            .collect();
        assert_eq!(resolve(serde_json::json!(all))?.len(), 6);
        assert!(resolve(serde_json::json!(["FDSN:CI_XYZ__H_H_Z"])).is_err());
        assert!(
            resolve(serde_json::json!([{
                "source": DEVELOPMENT_ADDITIONAL_SOURCES[0], "assembly": assembly,
                "pasc_correction_continuity": true,
            }]))
            .is_err()
        );
        // Added lanes get their own configuration identity.
        let producer = eew_protocol::ProducerIdentity {
            component: "selection-test".to_owned(),
            build: eew_protocol::BuildIdentity {
                build_id: eew_protocol::OpaqueId::new("build", "selection-test")?,
                commit_sha: "0".repeat(40),
                version: "0.1.0".to_owned(),
                target: "test".to_owned(),
                dirty: false,
            },
            configuration_sha256: eew_protocol::Sha256Hex::parse(&"0".repeat(64))
                .map_err(|e| anyhow::anyhow!("{e}"))?,
        };
        let count = |source| -> anyhow::Result<String> {
            Ok(Station::with_verified_regional_assembly(
                source,
                producer.clone(),
                serde_json::from_value(assembly.clone())?,
            )?
            .configuration_sha256())
        };
        // Configuration identities describe the lane configuration, not the
        // station: the registered pair shares one, the added verticals another.
        let original = SOURCES
            .into_iter()
            .map(count)
            .collect::<anyhow::Result<std::collections::BTreeSet<_>>>()?;
        let added = DEVELOPMENT_ADDITIONAL_SOURCES
            .into_iter()
            .map(count)
            .collect::<anyhow::Result<std::collections::BTreeSet<_>>>()?;
        assert_eq!((original.len(), added.len()), (1, 1));
        assert!(original.is_disjoint(&added));
        Ok(())
    }

    /// Admitted records, the authored UTC origin and the capture directory guard.
    type AdmittedRecords = (
        Vec<Arc<eew_core::NormalizedWaveformRecord>>,
        eew_domain::UtcTimestamp,
        tempfile::TempDir,
    );

    /// Admits authored PASC count packets through the verified regional ingress.
    fn admitted_pasc_records(
        signals: Vec<Vec<i32>>,
    ) -> Result<AdmittedRecords, Box<dyn std::error::Error>> {
        use crate::{
            development_regional::regional_fixture::{metadata, qualified_count_samples_on_grid},
            recorded_regional::{Connection, Metadata, load_snapshots},
        };
        use eew_capture::{CaptureWriter, FilesystemCaptureStorage, verify_manifest_file};
        use eew_core::{Clock, ManualClock};
        use eew_domain::{
            DurationNanos, EndpointId, EvidenceClass, MonotonicTimestamp, ProviderId,
            RawRecordMetadata, RawTransportRecord, RecordIdentity, RecordSequence,
            ServerReceiptTimestamp, SourceIdentity, TransportSessionId,
        };
        use eew_protocol::ProtocolTimestamp;
        use sha2::{Digest, Sha256};
        use std::fs;

        const WIRE_SOURCE: &str = "SEEDLINK:CI_PASC:00_H_H_Z.2D";
        const ENDPOINT: &str = "seedlink4+plaintext://authored-hold.invalid:18000";
        let root = tempfile::tempdir()?;
        let storage = Arc::new(FilesystemCaptureStorage::open_existing(root.path())?);
        let utc = ProtocolTimestamp::parse("2017-01-10T00:00:00Z")?.utc();
        let clock = ManualClock::new(
            ServerReceiptTimestamp::new(utc),
            MonotonicTimestamp::from_nanos(0),
        );
        let xml = metadata("2000", "Authored quiet hold")
            .replace("Network code=\"XF\"", "Network code=\"CI\"")
            .replace("Station code=\"REG01\"", "Station code=\"PASC\"");
        let metadata_path = root.path().join("authored.xml");
        fs::write(&metadata_path, &xml)?;
        let snapshots = load_snapshots(&[Metadata {
            path: metadata_path,
            sha256: format!("{:x}", Sha256::digest(xml.as_bytes())),
            provider_id: "authored-hold".to_owned(),
            endpoint_id: ENDPOINT.to_owned(),
            session_id: "authored-hold".to_owned(),
            retrieved_at: clock.now()?.utc,
            source_url: "https://authored-hold.invalid/stations".to_owned(),
            parser_identity: eew_ingest::StationXmlAdmissionProfile::LegacyV2
                .parser_identity()
                .to_owned(),
        }])?;
        let config: Connection = serde_json::from_value(serde_json::json!({
            "id":"a", "provider_id":"authored-hold", "host":"authored-hold.invalid",
            "port":18000, "protocol":"v4", "security":"plaintext",
            "capture_directory":root.path(),
            "subscriptions":[{"network":"CI","station":"PASC","selectors":["00_H_H_Z.2D"]}]
        }))?;
        let mut ingress = config.ingress()?;
        let mut records = Vec::new();
        for (index, signal) in signals.into_iter().enumerate() {
            let sequence = u64::try_from(index)? + 1;
            let wire = qualified_count_samples_on_grid(
                "HHZ",
                u8::try_from(index)?,
                0,
                93,
                signal,
                sequence,
            )?;
            clock.advance(DurationNanos::from_nanos(1_000_000_000))?;
            let raw = RawTransportRecord::new(
                RawRecordMetadata::new(
                    RecordIdentity::new(
                        ProviderId::new("authored-hold")?,
                        EndpointId::new(ENDPOINT)?,
                        TransportSessionId::new("authored-hold")?,
                        SourceIdentity::new(WIRE_SOURCE, WIRE_SOURCE)?,
                        RecordSequence::new(sequence)?,
                    ),
                    clock.now()?.utc,
                    clock.now()?.monotonic,
                    EvidenceClass::SyntheticFaultInjection,
                ),
                wire,
            )?;
            let captured = CaptureWriter::new(storage.clone()).capture(&raw)?;
            let verified = verify_manifest_file(storage.as_ref(), &captured.manifest_file)?;
            records.push(Arc::new(
                ingress.admit_verified(&verified, &[&snapshots[0]])?.record,
            ));
        }
        Ok((records, utc, root))
    }

    /// Journal frames, completed-window dispositions and the lane summary.
    type LaneReplay = (
        Vec<serde_json::Value>,
        Vec<serde_json::Value>,
        serde_json::Value,
    );

    /// Replays authored quiet PASC counts with one confirmed spike in second 30
    /// through the default lane and the research-only quiet hold.
    fn authored_spike_lane_frames(hold: bool) -> Result<LaneReplay, Box<dyn std::error::Error>> {
        use eew_core::ManualClock;
        use eew_domain::{DurationNanos, MonotonicTimestamp, ServerReceiptTimestamp};
        use eew_protocol::{BuildIdentity, OpaqueId, ProducerIdentity, Sha256Hex};

        let quiet = |i: usize| [1, 3, 5, 2, -1, -3, -5, -2][i % 8];
        let signals = (0..40)
            .map(|second| {
                (0..100)
                    .map(|i| {
                        if second == 30 && i == 50 {
                            4_000
                        } else {
                            quiet(i)
                        }
                    })
                    .collect()
            })
            .collect();
        let (records, utc, _root) = admitted_pasc_records(signals)?;
        let producer = ProducerIdentity {
            component: "authored-hold".to_owned(),
            build: BuildIdentity {
                build_id: OpaqueId::new("build", "authored-hold")?,
                commit_sha: "0".repeat(40),
                version: "0.1.0".to_owned(),
                target: "authored".to_owned(),
                dirty: false,
            },
            configuration_sha256: Sha256Hex::parse(&"0".repeat(64))?,
        };
        let assembly = serde_json::json!({"release":"precision_aligned_channel_or_deadline",
            "maximum_wait_nanos":7_000_000_000_u64});
        let selection: Selection = serde_json::from_value(serde_json::json!({
            "sources":[{"source":QUALIFIED_COUNT_PASC_SOURCE, "assembly":assembly,
                "quiet_hold_across_spike_exclusion":hold}],
            "assembly":assembly,
        }))?;
        let source = selection
            .resolve(DevelopmentSeedLinkFormat::MiniSeed2)?
            .into_values()
            .next()
            .ok_or("missing source")?;
        let mut lane = super::Lane::new(source, producer, None, false)?;
        let clock = ManualClock::new(
            ServerReceiptTimestamp::new(utc),
            MonotonicTimestamp::from_nanos(0),
        );
        let mut frames = Vec::new();
        let mut dispositions = Vec::new();
        for record in &records {
            clock.advance(DurationNanos::from_nanos(1_000_000_000))?;
            let reports = lane
                .ingest(record, &clock)
                .into_iter()
                .chain(lane.advance(&clock, false));
            for report in reports {
                frames.extend(
                    report.journal["frames"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .cloned(),
                );
                if let super::WindowChange::Completed(batch) = &report.window {
                    for window in std::iter::once(&batch.latest).chain(&batch.earlier_refusals) {
                        dispositions.push(serde_json::to_value(window)?);
                    }
                }
            }
        }
        Ok((frames, dispositions, lane.summary()))
    }

    #[test]
    fn quiet_hold_keeps_a_warm_detector_across_a_confirmed_spike_frame()
    -> Result<(), Box<dyn std::error::Error>> {
        // Original sample UTC of each authored second, with the 93 µs correction.
        let second_of = |frame: &serde_json::Value| {
            frame["input"]["output_start_utc"]
                .as_i64()
                .map(|start| (start - 1_484_006_400_000_093_000) / 1_000_000_000)
        };
        let at = |frames: &[serde_json::Value], second: i64| -> Result<serde_json::Value, String> {
            let mut matching = frames
                .iter()
                .filter(|frame| second_of(frame) == Some(second));
            match (matching.next(), matching.next()) {
                (Some(frame), None) => Ok(frame.clone()),
                _ => Err(format!("expected one frame for authored second {second}")),
            }
        };
        let candidates = |frames: &[serde_json::Value]| -> Vec<(i64, serde_json::Value)> {
            frames
                .iter()
                .flat_map(|frame| {
                    let second = second_of(frame).unwrap_or(-1);
                    frame["candidates"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(move |candidate| (second, candidate["payload"].clone()))
                })
                .collect()
        };
        let spike_reasons = serde_json::json!([
            {"reason":"causal_spike","count":1},
            {"reason":"noise_unavailable","detail":"faulted_record_excluded_from_baseline"},
        ]);

        let (original, original_windows, original_summary) = authored_spike_lane_frames(false)?;
        let excluded = at(&original, 30)?;
        assert_eq!(
            excluded["input"]["health"]["detection_recommendation"],
            "exclude"
        );
        assert_eq!(excluded["input"]["health"]["reasons"], spike_reasons);
        assert_eq!(
            excluded["detector_resets"],
            serde_json::json!([{"reason":"health_excluded"}])
        );
        assert!(excluded.get("detector_held_quiet").is_none());
        let restarted = at(&original, 31)?;
        assert_eq!(
            restarted["detector_resets"],
            serde_json::json!([{"reason":"first_frame"}])
        );
        assert_eq!(restarted["diagnostics"]["warmup_samples_after_step"], 100);
        assert_eq!(restarted["diagnostics"]["opening_threshold_tests"], 0);
        assert!(candidates(&original).is_empty());

        let (held, held_windows, held_summary) = authored_spike_lane_frames(true)?;
        assert_eq!(
            at(&held, 29)?["diagnostics"]["opening_threshold_tests"],
            100
        );
        let skipped = at(&held, 30)?;
        assert_eq!(skipped["input"]["health"]["reasons"], spike_reasons);
        assert_eq!(skipped["detector_resets"], serde_json::json!([]));
        assert_eq!(skipped["detector_held_quiet"], true);
        assert_eq!(skipped["diagnostics"]["samples_observed"], 0);
        let continued = at(&held, 31)?;
        assert_eq!(continued["detector_resets"], serde_json::json!([]));
        assert_eq!(continued["diagnostics"]["warmup_samples_after_step"], 0);
        assert!(continued["diagnostics"]["opening_threshold_tests"].as_u64() > Some(0));
        // Known limit: the count filter's residual from the excluded spike reaches
        // the held detector in the next frame and crosses the unselected threshold.
        let [(second, candidate)] = candidates(&held).try_into().map_err(|found: Vec<_>| {
            format!("expected one residual candidate, found {}", found.len())
        })?;
        assert_eq!(second, 31);
        assert!(
            candidate["lineage"]["pipeline_identity"]
                .as_str()
                .is_some_and(|identity| identity
                    .ends_with("-> eew-station/qualified-count-frame-to-candidate/7"))
        );
        assert_eq!(held_summary["counters"]["held_quiet_frames"], 1);
        // Detector startup after each authored second's completed window.
        let progress = |windows: &[serde_json::Value], second: i64| {
            let window = windows
                .iter()
                .rev()
                .find(|window| {
                    window["observation"]["start_utc"].as_i64()
                        == Some(1_484_006_400_000_093_000 + second * 1_000_000_000)
                })
                .ok_or(format!("missing window for authored second {second}"))?;
            // The trigger accompanies startup progress; a peak needs tests.
            assert_eq!(
                window["observation"]["opening_threshold_millis"].as_u64(),
                window["observation"]["detector_startup_samples"]
                    .as_u64()
                    .map(|_| 4_000)
            );
            assert_eq!(
                window["observation"]["peak_tested_ratio_millis"].is_u64(),
                window["observation"]["opening_tests"].as_u64() > Some(0)
            );
            Ok::<_, String>((
                window["observation"]["detector_samples_since_reset"].as_u64(),
                window["observation"]["detector_startup_samples"].as_u64(),
            ))
        };
        let warm = progress(&original_windows, 29)?;
        assert!(warm.0 >= Some(1_000) && warm.1 == Some(1_000));
        // The default reset removes the detector, which then restarts from zero.
        assert_eq!(progress(&original_windows, 30)?, (None, None));
        assert_eq!(progress(&original_windows, 31)?, (Some(100), Some(1_000)));
        // The hold keeps the count across the skipped window and continues.
        assert_eq!(progress(&held_windows, 29)?, warm);
        assert_eq!(progress(&held_windows, 30)?, warm);
        assert_eq!(
            progress(&held_windows, 31)?,
            (warm.0.map(|since| since + 100), Some(1_000))
        );
        // The station monitor's completed window keeps the legacy form by default.
        let withheld = |windows: &[serde_json::Value], value: serde_json::Value| {
            windows
                .iter()
                .filter(|window| window["disposition"] == value)
                .count()
        };
        assert_eq!(
            withheld(
                &original_windows,
                serde_json::json!({"state":"health_withheld"})
            ),
            1
        );
        assert_eq!(
            withheld(
                &held_windows,
                serde_json::json!({"state":"health_withheld","detector_held":true})
            ),
            1
        );
        assert_eq!(
            withheld(
                &held_windows,
                serde_json::json!({"state":"health_withheld"})
            ),
            0
        );
        assert!(
            original_summary["counters"]
                .get("held_quiet_frames")
                .is_none()
        );
        assert_ne!(
            held_summary["configuration_sha256"],
            original_summary["configuration_sha256"]
        );
        Ok(())
    }

    #[test]
    fn exact_contiguous_prefix_is_disclosed_only_after_window_closure()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::{
            development_regional::regional_fixture::{metadata, qualified_count_packet_on_grid},
            recorded_regional::{Connection, Metadata, load_snapshots},
        };
        use eew_capture::{CaptureWriter, FilesystemCaptureStorage, verify_manifest_file};
        use eew_core::{Clock, ManualClock};
        use eew_domain::{
            DurationNanos, EndpointId, EvidenceClass, MonotonicTimestamp, ProviderId,
            RawRecordMetadata, RawTransportRecord, RecordIdentity, RecordSequence,
            ServerReceiptTimestamp, SourceIdentity, TransportSessionId,
        };
        use eew_protocol::{
            BuildIdentity, OpaqueId, ProducerIdentity, ProtocolTimestamp, Sha256Hex,
        };
        use sha2::{Digest, Sha256};
        use std::{fs, sync::Arc};

        const SOURCE: &str = "FDSN:CI_PASC_00_H_H_Z";
        const WIRE_SOURCE: &str = "SEEDLINK:CI_PASC:00_H_H_Z.2D";
        const ENDPOINT: &str = "seedlink4+plaintext://authored-prefix.invalid:18000";
        let root = tempfile::tempdir()?;
        let storage = Arc::new(FilesystemCaptureStorage::open_existing(root.path())?);
        let utc = ProtocolTimestamp::parse("2017-01-10T00:00:00Z")?.utc();
        let clock = ManualClock::new(
            ServerReceiptTimestamp::new(utc),
            MonotonicTimestamp::from_nanos(0),
        );
        clock.advance(DurationNanos::from_nanos(1_000_000_000))?;
        let xml = metadata("2000", "Authored count-window prefix")
            .replace("Network code=\"XF\"", "Network code=\"CI\"")
            .replace("Station code=\"REG01\"", "Station code=\"PASC\"");
        let metadata_path = root.path().join("authored.xml");
        fs::write(&metadata_path, &xml)?;
        let snapshots = load_snapshots(&[Metadata {
            path: metadata_path,
            sha256: format!("{:x}", Sha256::digest(xml.as_bytes())),
            provider_id: "authored-prefix".to_owned(),
            endpoint_id: ENDPOINT.to_owned(),
            session_id: "authored-count".to_owned(),
            retrieved_at: clock.now()?.utc,
            source_url: "https://authored-prefix.invalid/stations".to_owned(),
            parser_identity: eew_ingest::StationXmlAdmissionProfile::LegacyV2
                .parser_identity()
                .to_owned(),
        }])?;
        let config: Connection = serde_json::from_value(serde_json::json!({
            "id":"a", "provider_id":"authored-prefix", "host":"authored-prefix.invalid",
            "port":18000, "protocol":"v4", "security":"plaintext",
            "capture_directory":root.path(),
            "subscriptions":[{"network":"CI","station":"PASC","selectors":["00_H_H_Z.2D"]}]
        }))?;
        let mut ingress = config.ingress()?;
        let mut records = Vec::new();
        let receipt_clock = clock.clone();
        for (sequence, start, samples) in [(1, 0, 72), (2, 720_000_000, 100)] {
            let wire = qualified_count_packet_on_grid("HHZ", 0, start, 93, samples, sequence)?;
            let raw = RawTransportRecord::new(
                RawRecordMetadata::new(
                    RecordIdentity::new(
                        ProviderId::new("authored-prefix")?,
                        EndpointId::new(ENDPOINT)?,
                        TransportSessionId::new("authored-count")?,
                        SourceIdentity::new(WIRE_SOURCE, WIRE_SOURCE)?,
                        RecordSequence::new(sequence)?,
                    ),
                    receipt_clock.now()?.utc,
                    receipt_clock.now()?.monotonic,
                    EvidenceClass::SyntheticFaultInjection,
                ),
                wire,
            )?;
            let captured = CaptureWriter::new(storage.clone()).capture(&raw)?;
            let verified = verify_manifest_file(storage.as_ref(), &captured.manifest_file)?;
            records.push(Arc::new(
                ingress.admit_verified(&verified, &[&snapshots[0]])?.record,
            ));
            receipt_clock.advance(DurationNanos::from_nanos(6_000_000_000))?;
        }
        assert_eq!(
            records[0]
                .admitted_miniseed()
                .expected_next_sample_time_utc(),
            records[1].admitted_miniseed().start_time_utc(),
        );
        let producer = ProducerIdentity {
            component: "authored-prefix".to_owned(),
            build: BuildIdentity {
                build_id: OpaqueId::new("build", "authored-prefix")?,
                commit_sha: "0".repeat(40),
                version: "0.1.0".to_owned(),
                target: "authored".to_owned(),
                dirty: false,
            },
            configuration_sha256: Sha256Hex::parse(&"0".repeat(64))?,
        };
        for (release, wait, expected) in [
            ("deadline", 250_000_000_u64, true),
            ("complete_channel_or_deadline", 7_000_000_000, false),
        ] {
            let selection: Selection = serde_json::from_value(serde_json::json!({
                "sources":[SOURCE], "assembly":{"release":release, "maximum_wait_nanos":wait},
            }))?;
            let source = selection
                .resolve(DevelopmentSeedLinkFormat::MiniSeed2)?
                .into_values()
                .next()
                .unwrap();
            let mut lane = super::Lane::new(source, producer.clone(), None, false)?;
            let clock = ManualClock::new(
                ServerReceiptTimestamp::new(utc),
                MonotonicTimestamp::from_nanos(0),
            );
            clock.advance(DurationNanos::from_nanos(1_000_000_000))?;
            assert!(
                lane.ingest(&records[0], &clock)
                    .unwrap()
                    .closed_prefix
                    .is_none()
            );
            clock.advance(DurationNanos::from_nanos(250_000_000))?;
            let closed = lane.advance(&clock, false);
            assert_eq!(closed.is_some(), expected);
            if let Some(closed) = closed {
                let super::WindowChange::Completed(completed) = closed.window else {
                    return Err("first record's completed count window is unavailable".into());
                };
                assert_eq!(
                    completed.latest.observation.capture_record_id.as_str(),
                    records[0].input_record_id(),
                );
                assert!(closed.closed_prefix.is_none());
            }
            clock.advance(DurationNanos::from_nanos(5_750_000_000))?;
            let report = lane.ingest(&records[1], &clock).unwrap();
            assert_eq!(report.closed_prefix.is_some(), expected);
            if let Some(prefix) = report.closed_prefix {
                assert_eq!(prefix.closed_prefix_samples, 28);
                assert_eq!(prefix.source_sample_count, 100);
                assert_eq!(
                    prefix.capture_record_id.as_str(),
                    records[1].input_record_id()
                );
                assert_eq!(
                    prefix.capture_parent().sha256,
                    Some(Sha256Hex::parse(&records[1].capture().unwrap().chunk_id)?),
                );
                assert_eq!(
                    prefix.finalized_through_start_utc,
                    records[0].admitted_miniseed().start_time_utc()
                );
                assert!(prefix.matches_channel(
                    &eew_backend::live_station::view::Channel::from_record(&records[1])
                ));
                assert!(matches!(report.window, super::WindowChange::Unchanged));
            }
        }
        Ok(())
    }
}

#[derive(Default, Serialize)]
struct Counters {
    frames: u64,
    valid_samples: u64,
    opening_threshold_tests: u64,
    opening_threshold_crossings: u64,
    candidates: u64,
    resets: u64,
    #[serde(skip_serializing_if = "is_zero")]
    held_quiet_frames: u64,
    cold_overlap_withheld: u64,
}

const fn is_zero(value: &u64) -> bool {
    *value == 0
}

pub(super) enum WindowChange {
    Unchanged,
    Withheld,
    Completed(Box<CompletedBatch>),
}

pub(super) struct Report {
    pub journal: Value,
    pub window: WindowChange,
    pub closed_prefix: Option<ClosedPrefix>,
}

pub(super) struct Lane {
    pub source: &'static str,
    processor: Station,
    cold_floor: Option<UtcTimestamp>,
    failure: Option<String>,
    verified_handoffs: bool,
    counters: Counters,
}

impl Lane {
    pub fn new(
        selection: ResolvedSource,
        producer: ProducerIdentity,
        cold_floor: Option<UtcTimestamp>,
        verified_handoffs: bool,
    ) -> Result<Self> {
        let ResolvedSource {
            source,
            assembly,
            pasc_correction_continuity,
            quiet_hold_across_spike_exclusion,
        } = selection;
        let processor = if pasc_correction_continuity {
            Station::with_verified_regional_pasc_correction_assembly(
                producer,
                assembly,
                verified_handoffs,
            )?
        } else if verified_handoffs {
            Station::with_verified_regional_handoff_assembly(source, producer, assembly)?
        } else {
            Station::with_verified_regional_assembly(source, producer, assembly)?
        };
        let processor = if quiet_hold_across_spike_exclusion {
            processor.with_quiet_hold_across_spike_exclusion()?
        } else {
            processor
        };
        Ok(Self {
            source,
            processor,
            cold_floor,
            failure: None,
            verified_handoffs,
            counters: Counters::default(),
        })
    }

    pub fn can_carry_handoff_state(&self) -> bool {
        self.verified_handoffs && self.failure.is_none()
    }

    pub fn ingest(
        &mut self,
        record: &Arc<NormalizedWaveformRecord>,
        clock: &dyn Clock,
    ) -> Option<Report> {
        let mini = record.admitted_miniseed();
        if self.failure.is_some() || mini.source().source().canonical() != self.source {
            return None;
        }
        if let Some(floor) = self.cold_floor
            && mini.start_time_utc() < floor
        {
            self.counters.cold_overlap_withheld += 1;
            return Some(Report {
                journal: json!({"withheld_before_utc":floor, "reason":"overlaps_cold_native_prefix"}),
                window: WindowChange::Unchanged,
                closed_prefix: None,
            });
        }
        let update = self.processor.ingest(record, clock);
        let closed_prefix = update
            .as_ref()
            .ok()
            .and_then(|update| update.observation.as_ref())
            .and_then(|input| ClosedPrefix::from_accepted_input(record, input));
        self.observe(update).map(|mut report| {
            report.closed_prefix = closed_prefix;
            report
        })
    }

    pub fn advance(&mut self, clock: &dyn Clock, finish: bool) -> Option<Report> {
        if self.failure.is_some() {
            return None;
        }
        let update = self.processor.advance(clock, finish);
        self.observe(update)
    }

    pub fn reset(&mut self, replacement: bool) -> Value {
        self.counters.resets += 1;
        match self.processor.reset(replacement) {
            Ok(discarded) => {
                self.failure = None;
                json!({"discarded_pending_records":discarded,
                    "replacement_withhold_before_utc":self.processor.replacement_floor()})
            }
            Err(error) => {
                self.failure = Some(error.to_string());
                json!({"failure":self.failure})
            }
        }
    }

    fn observe(&mut self, update: Result<Update, eew_backend::BackendError>) -> Option<Report> {
        let update = match update {
            Ok(update) => update,
            Err(error) => {
                self.failure = Some(error.to_string());
                return Some(Report {
                    journal: json!({"failure":self.failure}),
                    window: WindowChange::Withheld,
                    closed_prefix: None,
                });
            }
        };
        if update.observation.is_none()
            && update.withheld_before.is_none()
            && update.frames.is_empty()
        {
            return None;
        }
        for frame in &update.frames {
            self.counters.frames += 1;
            self.counters.valid_samples += frame.valid_samples_offered;
            self.counters.opening_threshold_tests +=
                frame.diagnostics.opening_threshold_tests as u64;
            self.counters.opening_threshold_crossings +=
                frame.diagnostics.opening_threshold_crossings as u64;
            self.counters.candidates += frame.candidates.len() as u64;
            self.counters.held_quiet_frames += u64::from(frame.detector_held_quiet);
        }
        let window = match update.frames.split_last() {
            Some((frame, earlier)) => {
                frame
                    .count_window
                    .clone()
                    .map_or(WindowChange::Withheld, |window| {
                        let earlier = earlier
                            .iter()
                            .filter_map(|frame| frame.count_window.as_ref());
                        WindowChange::Completed(Box::new(CompletedBatch::from_windows(
                            window, earlier,
                        )))
                    })
            }
            None => WindowChange::Unchanged,
        };
        Some(Report {
            journal: json!({"input_observation":update.observation,"withheld_before_utc":update.withheld_before,
                "frames":update.frames}),
            window,
            closed_prefix: None,
        })
    }

    pub fn summary(&self) -> Value {
        json!({"canonical_source":self.source,
            "configuration_sha256":self.processor.configuration_sha256(),
            "cold_native_withhold_before_utc":self.cold_floor,"failure":self.failure,
            "counters":self.counters,"warning_capability":false})
    }
}
