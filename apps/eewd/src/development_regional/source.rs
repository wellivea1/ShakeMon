//! Finite source and arrival revisions from admitted native station picks.

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use anyhow::{Context, Result, ensure};
use eew_backend::{
    live_station::motion, site::policy::PolicyRule, source::live::Publisher,
    station_motion::MagnitudeWaveformWindow,
};
use eew_capture::CaptureStorage;
use eew_core::{Clock, ClockReading, ComponentGroupRetirement, NormalizedWaveformRecord};
use eew_domain::{MonotonicTimestamp, UtcTimestamp};
use eew_ingest::SeedLinkStationKey;
use eew_protocol::{
    OpaqueId, ProducerIdentity, ProductEnvelope, ProductKind, Sha256Hex,
    signed::source_fitting_config::{DETACHED_SIGNATURE_BYTES, TrustedSourceFittingKey},
};
use serde_json::{Value, json};

use super::{
    AuthorityClock, SourceSelection, conditional_policy, derived, hash, read_bounded,
    site_arrivals, source_prediction,
};
use std::collections::BTreeMap;

pub(super) const JOURNAL_NAME: &str = "regional-source.journal";
const EVENT_LEDGER_DIRECTORY: &str = "regional-source-events";

pub(super) const CONFIG_NAME: &str = "regional-source-config.json";
const SIGNATURE_NAME: &str = "regional-source-config.sig";

/// Caller-supplied detached source signature and independently trusted key.
pub struct SourceSignature {
    pub path: PathBuf,
    pub trusted_key: TrustedSourceFittingKey,
}

struct VerifiedSignature {
    original: Vec<u8>,
    key_sha256: Sha256Hex,
}

pub(super) struct AdmittedConfiguration {
    original: Vec<u8>,
    signature: Option<VerifiedSignature>,
}

pub(super) fn admit<'a>(
    selection: Option<&'a SourceSelection>,
    signature: Option<&SourceSignature>,
) -> Result<Option<(&'a SourceSelection, AdmittedConfiguration)>> {
    let Some(selection) = selection else {
        ensure!(
            signature.is_none(),
            "regional source signature requires verified_source"
        );
        return Ok(None);
    };
    let original = selection.read()?;
    let signature = signature
        .map(|signature| -> Result<_> {
            let detached = read_bounded(&signature.path, DETACHED_SIGNATURE_BYTES)
                .context("read detached regional source signature")?;
            signature.trusted_key.verify(&original, &detached)?;
            let _validated = eew_backend::source::live::decode_configuration(&original)?;
            Ok(VerifiedSignature {
                original: detached,
                key_sha256: signature.trusted_key.identity(),
            })
        })
        .transpose()?;
    Ok(Some((
        selection,
        AdmittedConfiguration {
            original,
            signature,
        },
    )))
}

impl AdmittedConfiguration {
    pub(super) fn retain(&self, storage: &impl CaptureStorage) -> Result<()> {
        storage.write_immutable(CONFIG_NAME, &self.original)?;
        if let Some(signature) = &self.signature {
            storage.write_immutable(SIGNATURE_NAME, &signature.original)?;
        }
        Ok(())
    }
}

pub(super) fn declaration(selection: &SourceSelection, config: &AdmittedConfiguration) -> Value {
    let mut value = derived::declaration(JOURNAL_NAME);
    value["authority"] = json!(selection.authority);
    value["original_config_sha256"] = json!(hash(&config.original));
    value["original_config"] = json!(CONFIG_NAME);
    if let Some(signature) = &config.signature {
        value["authentication"] = json!({
            "signature": SIGNATURE_NAME,
            "signature_sha256": hash(&signature.original),
            "signer_sha256": signature.key_sha256,
        });
    }
    value["input"] = json!(
        "verified selected station epochs and original candidate and pick revisions admitted to the ordered station journal"
    );
    if selection.local_magnitude {
        value["local_magnitude"] = json!(true);
        value["magnitude_input"] = json!(
            "causal waveform witnesses and their original motion products in the admitted station batch"
        );
    }
    value
}

#[derive(Clone)]
pub(super) struct Dispatch {
    source: derived::Dispatch<Work>,
    receiver_reoffer_at: Arc<AtomicU64>,
}

impl Dispatch {
    pub(super) fn failed(&self) -> bool {
        self.source.failed()
    }

    pub(super) fn receiver_reoffer_at(&self) -> Option<MonotonicTimestamp> {
        let at = self.receiver_reoffer_at.load(Ordering::Acquire);
        (at != 0).then(|| MonotonicTimestamp::from_nanos(at))
    }
}

pub(super) struct Run {
    source: derived::Run<Source>,
    receiver_reoffer_at: Arc<AtomicU64>,
    sites: Option<site_arrivals::Run>,
    prediction: Option<source_prediction::Run>,
    policy: Option<conditional_policy::Run>,
}

impl Run {
    pub(super) fn dispatch(&self) -> Dispatch {
        Dispatch {
            source: self.source.dispatch.clone(),
            receiver_reoffer_at: self.receiver_reoffer_at.clone(),
        }
    }

    pub(super) async fn finish(self) -> Value {
        let mut source = self.source.finish().await;
        let upstream_closed =
            source["journal_terminal_state"] == "closed" && source["failure"].is_null();
        if let Some(sites) = self.sites {
            if !upstream_closed {
                sites
                    .dispatch
                    .status
                    .fail("regional source upstream unconfirmed or failed");
            }
            source["site_references"] = sites.finish().await;
        }
        if let Some(prediction) = self.prediction {
            if !upstream_closed {
                prediction
                    .dispatch
                    .status
                    .fail("regional source upstream unconfirmed or failed");
            }
            source["predictions"] = prediction.finish().await;
        }
        if let Some(policy) = self.policy {
            let parents_closed = [&source["site_references"], &source["predictions"]]
                .into_iter()
                .all(|track| {
                    track["journal_terminal_state"] == "closed" && track["failure"].is_null()
                });
            source["conditional_policy"] = policy.finish(upstream_closed && parents_closed).await;
        }
        source
    }
}

#[derive(Clone, Default)]
pub(super) struct MagnitudeBatch {
    pub(super) windows: Vec<MagnitudeWaveformWindow>,
    pub(super) failed: bool,
}

#[derive(Clone)]
pub(super) struct Work {
    receiver: Option<(Arc<NormalizedWaveformRecord>, Option<UtcTimestamp>)>,
    products: Vec<ProductEnvelope>,
    retirements: Vec<ComponentGroupRetirement>,
    station: SeedLinkStationKey,
    reset: Option<Reset>,
    magnitude: MagnitudeBatch,
}

#[derive(Clone, Copy)]
pub(super) enum Reset {
    SelectedGenerationChanged,
    NativeNormalizationRefused,
    StationProcessingFailed,
}

pub(super) fn offer(
    dispatch: &Dispatch,
    station: &SeedLinkStationKey,
    receiver: Option<(Arc<NormalizedWaveformRecord>, Option<UtcTimestamp>)>,
    products: &[ProductEnvelope],
    retirements: &[(ComponentGroupRetirement, usize)],
    reset: Option<Reset>,
    magnitude: MagnitudeBatch,
) {
    let products = products.iter().filter(|product| {
        matches!(
            product.product_kind,
            ProductKind::DetectionObservation | ProductKind::PhasePick
        )
    });
    if reset.is_some()
        || magnitude.failed
        || !magnitude.windows.is_empty()
        || receiver.is_some()
        || !retirements.is_empty()
        || products.clone().next().is_some()
    {
        dispatch.source.offer(Work {
            station: station.clone(),
            receiver,
            products: products.cloned().collect(),
            retirements: retirements
                .iter()
                .map(|(closed, _)| closed.clone())
                .collect(),
            reset,
            magnitude,
        });
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn start(
    root: &Path,
    minimum_free_bytes: u64,
    mut producer: ProducerIdentity,
    selection: &SourceSelection,
    config: &AdmittedConfiguration,
    started: ClockReading,
    bindings: crate::regional_station::DetectorBindings,
    station_scoped: bool,
    clock: Arc<AuthorityClock>,
    sites: Option<site_arrivals::Configuration>,
    prediction: Option<source_prediction::Configuration>,
    policy: Option<conditional_policy::Configuration>,
    source_ready: Option<super::station_view::SourceReady>,
) -> Result<Run> {
    let bytes = &config.original;
    let mut header = json!({"selection":declaration(selection, config)});
    let mut publisher = if station_scoped {
        header["station_detector_configurations"] =
            json!(crate::regional_station::station_detector_pins(&bindings));
        let make_publisher = if selection.local_magnitude {
            Publisher::new_regional_station_scoped_with_local_magnitude
        } else {
            Publisher::new_regional_station_scoped
        };
        make_publisher(
            &producer,
            bytes,
            &selection.authority,
            started.utc.utc(),
            bindings,
        )?
    } else {
        let first = bindings
            .values()
            .next()
            .context("verified source requires a station configuration")?;
        producer.configuration_sha256 = first.configuration_sha256;
        header["station_detector_configuration_sha256"] = json!(producer.configuration_sha256);
        Publisher::new_regional(&producer, bytes, &selection.authority, started.utc.utc())?
    };
    header["configuration_sha256"] = json!(publisher.summary.configuration_sha256);
    let (inspection, inspection_view) = policy
        .as_ref()
        .filter(|_| source_ready.is_some())
        .map(|config| eew_backend::site::policy::source_inspection::channel(&config.policy))
        .map_or((None, None), |(send, receive)| (Some(send), Some(receive)));
    let policy = policy
        .map(|config| {
            ensure!(
                matches!(&config.policy.profile().rule, PolicyRule::ConditionalSource { velocity_model, .. }
                    if velocity_model == &publisher.summary.config.source.fitting.model),
                "conditional source policy velocity model differs from the regional source"
            );
            publisher.register_event_ledger(
                &root.join(EVENT_LEDGER_DIRECTORY),
                crate::current_binary_hash()?,
                clock.clone(),
            )?;
            header["registered_event_ledger"] = event_anchor_summary(
                publisher.event_ledger_anchor().context("missing registered event startup anchor")?,
            );
            conditional_policy::start(
                root,
                minimum_free_bytes,
                producer.clone(),
                config,
                started,
                clock.clone(),
                inspection,
            )
        })
        .transpose()?;
    let prediction = prediction
        .map(|configuration| {
            source_prediction::start(
                root,
                minimum_free_bytes,
                configuration,
                &publisher.summary,
                started,
                clock.clone(),
                policy.as_ref().map(|(_, parents)| parents.clone()),
                source_ready.is_some(),
            )
        })
        .transpose()?;
    let (prediction, prediction_view) =
        prediction.map_or((None, None), |(run, receiver)| (Some(run), receiver));
    let sites = sites
        .map(|sites| {
            site_arrivals::start(
                root,
                minimum_free_bytes,
                producer,
                sites,
                &publisher.summary,
                started,
                clock.clone(),
                policy.as_ref().map(|(_, parents)| parents.clone()),
                source_ready.is_some(),
            )
        })
        .transpose()?;
    let (sites, site_view) = sites.map_or((None, None), |(run, receiver)| (Some(run), receiver));
    let (view, ready) = if let Some(ready) = source_ready {
        let (sender, receiver) = publisher.regional_publication_channel()?;
        (Some(sender), Some((ready, receiver)))
    } else {
        (None, None)
    };
    let receiver_reoffer_at = Arc::new(AtomicU64::new(0));
    let source = derived::Run::start(
        root,
        derived::journal_storage(minimum_free_bytes, None),
        Source {
            publisher,
            receiver_reoffer_at: receiver_reoffer_at.clone(),
            sites: sites.as_ref().map(|run| run.dispatch.clone()),
            prediction: prediction.as_ref().map(|run| run.dispatch.clone()),
            conditional_event_custody: policy.is_some(),
            view,
        },
        started,
        clock,
        header,
        None,
    )?;
    if let Some((ready, source)) = ready {
        ready
            .send(Some(super::station_view::RegionalSourceViews {
                source,
                prediction: prediction_view,
                sites: site_view,
                conditional_inspection: inspection_view,
            }))
            .unwrap_or(());
    }
    Ok(Run {
        source,
        receiver_reoffer_at,
        sites,
        prediction,
        policy: policy.map(|(run, _)| run),
    })
}

pub(super) struct Source {
    publisher: Publisher,
    receiver_reoffer_at: Arc<AtomicU64>,
    sites: Option<site_arrivals::Dispatch>,
    prediction: Option<source_prediction::Dispatch>,
    conditional_event_custody: bool,
    view: Option<eew_backend::source::live::RegionalSourceSender>,
}

impl Source {
    fn publish_to_view(&self, products: &[ProductEnvelope]) {
        if let Some(view) = &self.view
            && let Err(error) = view.offer_admitted(products)
        {
            tracing::debug!(%error, "regional source presentation unavailable");
        }
    }
}

impl derived::Input for Work {
    fn accounted_bytes(&self) -> Result<usize> {
        let record_bytes = self
            .receiver
            .as_ref()
            .map_or(0, |(record, prior_finalized)| {
                // Overestimate the original and physical sample storage at eight
                // bytes per value. The StationXML allocation is independently bounded.
                record
                    .admitted_miniseed()
                    .raw_record()
                    .len()
                    .saturating_add(record.original_samples().len().saturating_mul(16))
                    .saturating_add(prior_finalized.map_or(0, |_| size_of::<UtcTimestamp>()))
            });
        let magnitude_bytes =
            self.magnitude
                .windows
                .iter()
                .try_fold(0_usize, |total, window| {
                    Ok::<_, eew_backend::BackendError>(
                        total.saturating_add(window.accounted_payload_bytes()?),
                    )
                })?;
        Ok(record_bytes
            .saturating_add(derived::product_bytes(&self.products)?)
            .saturating_add(serde_json::to_vec(&self.retirements)?.len())
            .saturating_add(magnitude_bytes))
    }

    fn withdrawal_trigger(&self) -> Option<(&'static str, &SeedLinkStationKey)> {
        self.reset.map(|reset| {
            let trigger = match reset {
                Reset::SelectedGenerationChanged => "selected_station_generation_changed",
                Reset::NativeNormalizationRefused => "station_normalization_refused",
                Reset::StationProcessingFailed => "station_processing_failure",
            };
            (trigger, &self.station)
        })
    }
}

impl derived::Track for Source {
    type Input = Work;
    const NAME: &'static str = "source";
    const UPDATE: &'static str = "native_source_update";
    const JOURNAL_FILE: &'static str = "regional-source.jsonl";

    fn update(&mut self, work: Option<&Work>, clock: &dyn Clock) -> Result<Vec<ProductEnvelope>> {
        let Some(work) = work else {
            return Ok(self.publisher.update(&[], clock)?);
        };
        for retirement in &work.retirements {
            self.publisher.retire_regional_receiver_group(retirement)?;
        }
        if work.reset.is_some() {
            return Ok(self
                .publisher
                .reset_stations(std::slice::from_ref(&work.station), clock)?);
        }
        if let Some((record, prior_finalized)) = &work.receiver {
            ensure!(
                record.capture().is_some(),
                "regional source epoch requires verified raw custody"
            );
            self.publisher
                .register_with_finalized_progress(record, *prior_finalized, clock)?;
        }
        if work.magnitude.failed {
            self.publisher
                .retire_regional_magnitude_station(&work.station);
        }
        if !work.magnitude.windows.is_empty() {
            self.publisher.admit_regional_magnitude_waveforms(
                &work.station,
                work.magnitude.windows.clone(),
                clock.now()?,
            )?;
        }
        Ok(self
            .publisher
            .update_station(&work.station, &work.products, clock)?)
    }

    fn publication_expiry(
        product: &ProductEnvelope,
        batch: &[ProductEnvelope],
    ) -> Result<Option<MonotonicTimestamp>> {
        Ok(Some(
            eew_backend::source::live::regional_publication_expiry(product, batch)?,
        ))
    }

    fn withdraw(
        &mut self,
        confirmed: &[ProductEnvelope],
        reading: ClockReading,
        reason: &str,
    ) -> Result<Vec<ProductEnvelope>> {
        if let Some(sites) = self.sites.take() {
            site_arrivals::offer(&sites, &BTreeMap::new());
        }
        if let Some(prediction) = self.prediction.take() {
            source_prediction::upstream_closed(&prediction);
        }
        Ok(motion::withdrawals(confirmed, reading, reason)?)
    }

    fn retry_at(&self) -> Option<eew_domain::MonotonicTimestamp> {
        self.publisher
            .fit_retry()
            .map(|retry| retry.retry_at_monotonic)
    }

    fn take_fit_work_transition(&mut self) -> Option<eew_backend::source::live::FitWorkTransition> {
        use eew_backend::source::live::{FitWorkLimit, FitWorkTransition};

        let transition = self.publisher.take_fit_work_transition();
        if let Some(FitWorkTransition::Deferred(retry)) = transition
            && retry.limit == FitWorkLimit::ReceiverEpochs
        {
            self.receiver_reoffer_at
                .store(retry.retry_at_monotonic.nanos(), Ordering::Release);
        }
        transition
    }

    fn admitted(&self, heads: &BTreeMap<OpaqueId, ProductEnvelope>) {
        if let Some(sites) = &self.sites {
            site_arrivals::offer(sites, heads);
        }
    }

    fn admitted_batch(&self, products: &[ProductEnvelope]) {
        self.publish_to_view(products);
        if let Some(prediction) = &self.prediction {
            source_prediction::offer(prediction, products, self.conditional_event_custody);
        }
    }

    fn terminal_admitted(&self, products: &[ProductEnvelope]) {
        self.publish_to_view(products);
    }

    fn summary(&self) -> Value {
        let mut summary = json!(&self.publisher.summary);
        if let Some(anchor) = self.publisher.event_ledger_anchor() {
            summary["registered_event_ledger"] = event_anchor_summary(anchor);
        }
        if let Some(refusals) = self.publisher.availability_refusals() {
            summary["input_availability_refusals"] = json!(refusals);
        }
        summary
    }
}

fn event_anchor_summary(anchor: eew_backend::source::live::RegisteredSourceEventAnchor) -> Value {
    json!({
        "directory": EVENT_LEDGER_DIRECTORY,
        "registration_sha256": anchor.registration_sha256.to_hex(),
        "acknowledged_sequence": anchor.acknowledged_head.sequence,
        "acknowledged_commit_sha256": anchor.acknowledged_head.commit_sha256.to_hex(),
    })
}

#[cfg(test)]
mod admission_tests {
    use super::*;
    use eew_capture::FilesystemCaptureStorage;
    use eew_protocol::BuildIdentity;

    #[test]
    fn admitted_regional_source_retains_verified_bytes_and_the_same_model_identity() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let input = temp.path().join("source.json");
        let detached_path = temp.path().join("source.sig");
        let original = include_bytes!("../../../../tests/fixtures/source-fitting-config.json");
        let detached =
            include_bytes!("../../../../tests/fixtures/regional-source-fitting.signature.bin");
        // The checked signature uses the public RFC 8032 TEST 1 key.
        let key = TrustedSourceFittingKey::from_hex(
            "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
        )?;
        let signer_id = key.identity();
        std::fs::write(&input, original)?;
        std::fs::write(&detached_path, detached)?;
        let source_sha256 = hash(original);
        let selection: SourceSelection = serde_json::from_value(json!({
            "path":input, "sha256":source_sha256, "authority":"authored-regional-source",
        }))?;
        let proof = SourceSignature {
            path: detached_path.clone(),
            trusted_key: key,
        };
        let (_, unsigned) = admit(Some(&selection), None)?.context("digest-pinned source")?;
        let (selection, signed) =
            admit(Some(&selection), Some(&proof))?.context("signed source")?;
        assert!(
            declaration(selection, &unsigned)
                .get("authentication")
                .is_none()
        );
        assert_eq!(
            declaration(selection, &signed)["authentication"],
            json!({
                "signature": SIGNATURE_NAME, "signature_sha256": hash(detached), "signer_sha256": signer_id,
            })
        );

        std::fs::write(&input, b"changed after admission")?;
        std::fs::write(&detached_path, b"changed after admission")?;
        let storage = FilesystemCaptureStorage::new(temp.path().join("retained"))?;
        signed.retain(&storage)?;
        assert_eq!(storage.read(CONFIG_NAME)?, original.as_slice());
        assert_eq!(storage.read(SIGNATURE_NAME)?, detached.as_slice());

        let producer = ProducerIdentity {
            component: "authored.regional.source".to_owned(),
            build: BuildIdentity {
                build_id: OpaqueId::new("build_id", "authored.regional.source")?,
                commit_sha: "0".repeat(40),
                version: "0.1.0".to_owned(),
                target: "authored-test".to_owned(),
                dirty: false,
            },
            configuration_sha256: Sha256Hex::parse(&source_sha256).map_err(anyhow::Error::msg)?,
        };
        let start = UtcTimestamp::from_unix_nanos(1_800_000_000_000_000_000)?;
        let create = |configuration: &AdmittedConfiguration| {
            Publisher::new_regional(
                &producer,
                &configuration.original,
                &selection.authority,
                start,
            )
        };
        let verified = create(&signed)?;
        let baseline = create(&unsigned)?;
        assert_eq!(verified.original_config(), original.as_slice());
        assert_eq!(verified.summary.original_config_sha256, source_sha256);
        assert_eq!(
            verified.summary.config.source.fitting.model,
            baseline.summary.config.source.fitting.model
        );
        assert_eq!(
            verified.summary.configuration_sha256,
            baseline.summary.configuration_sha256
        );
        Ok(())
    }
}
