//! Client-owned loading for the bundled offline map context.
//!
//! The package is compiled into the reference client, so this boundary performs
//! no filesystem or network I/O. Admission and decoding run once on a named
//! background thread behind a one-result channel. Cancellation makes any late
//! result unreachable, and every failure becomes presentation state rather than
//! a failure of replay or scientific rendering.

use std::{
    error::Error,
    fmt,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, SyncSender, TryRecvError, sync_channel},
    },
    thread,
};

use eew_map_context::{
    ContextAdmissionError, ContextAdmissionErrorCategory, ContextAdmissionLimits,
    ContextAdmissionPolicy, DecodedQuantizedContextPackage, admit_context_manifest,
    decode_quantized_context_package, verify_context_package_bytes, verify_context_style_bytes,
};
use eew_viz::context::ContextLabel;

/// Bundled source/style/package manifest bytes.
pub const BUNDLED_MANIFEST: &[u8] =
    include_bytes!("../../../assets/map-context/natural-earth-v5.1.2/manifest-v1.json");
/// Exact semantic style bytes.
pub const BUNDLED_STYLE: &[u8] =
    include_bytes!("../../../assets/map-context/natural-earth-v5.1.2/style-v1.json");
/// Exact deterministic Natural Earth-derived package bytes.
pub const BUNDLED_PACKAGE: &[u8] =
    include_bytes!("../../../assets/map-context/natural-earth-v5.1.2/context-v1.json");

/// Stable client-loader receipt schema.
pub const CONTEXT_LOAD_RECEIPT_SCHEMA: &str = "eew.console.context-load/1";

const PACKAGE_BYTES: u64 = 417_285;
const PACKAGE_FEATURES: u64 = 859;
const PACKAGE_POINTS: u64 = 14_087;
const PACKAGE_LABEL_CANDIDATES: u64 = 243;

/// Human-facing immutable context identity.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContextIdentity {
    /// Exact source identity.
    pub source_id: String,
    /// Human-readable source name.
    pub source_name: String,
    /// Exact source version/commit identity.
    pub data_version: String,
    /// Semantic style identity.
    pub style_id: String,
    /// Voluntarily retained attribution.
    pub attribution: String,
    /// Exact immutable package SHA-256.
    pub package_sha256: String,
}

/// Value-free receipt for the background load and one-item decoded cache.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContextLoadReceipt {
    /// Receipt schema identity.
    pub schema_version: &'static str,
    /// Exact manifest SHA-256.
    pub manifest_sha256: String,
    /// Exact style SHA-256.
    pub style_sha256: String,
    /// Exact package SHA-256.
    pub package_sha256: String,
    /// Exact package bytes retained in the binary and decoded once.
    pub package_bytes: u64,
    /// Exact admitted features.
    pub features: u64,
    /// Exact admitted coordinate tuples.
    pub points: u64,
    /// Exact admitted label candidates.
    pub label_candidates: u64,
    /// Number of decoded packages retained by this loader; always one.
    pub cache_entries: u8,
    /// The bundled loader performs no network access.
    pub network_access: bool,
}

/// Exact admitted and decoded package held by the client-only cache.
#[derive(Clone, Debug)]
pub struct LoadedContext {
    decoded: DecodedQuantizedContextPackage,
    identity: ContextIdentity,
    receipt: ContextLoadReceipt,
}

impl LoadedContext {
    /// Fully validated decoded package.
    #[must_use]
    pub const fn decoded(&self) -> &DecodedQuantizedContextPackage {
        &self.decoded
    }

    /// Display identity and attribution.
    #[must_use]
    pub const fn identity(&self) -> &ContextIdentity {
        &self.identity
    }

    /// Value-free load/cache receipt.
    #[must_use]
    pub const fn receipt(&self) -> &ContextLoadReceipt {
        &self.receipt
    }
}

/// Stable client-visible context-load refusal.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ContextLoadError {
    /// The client cancelled the load and will ignore any late work.
    Cancelled,
    /// The operating system refused the bounded worker thread.
    WorkerUnavailable,
    /// The worker ended without publishing a result.
    WorkerDisconnected,
    /// Exact manifest/style/package admission or decoding failed.
    Admission {
        /// Stable stage name.
        stage: &'static str,
        /// Stable high-level category.
        category: ContextAdmissionErrorCategory,
        /// Path-free bounded failure detail.
        detail: String,
    },
}

impl fmt::Display for ContextLoadError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => formatter.write_str("offline context load cancelled"),
            Self::WorkerUnavailable => {
                formatter.write_str("offline context worker could not start")
            }
            Self::WorkerDisconnected => {
                formatter.write_str("offline context worker ended without a result")
            }
            Self::Admission {
                stage,
                category,
                detail,
            } => write!(
                formatter,
                "offline context {stage} failed ({}): {detail}",
                category.as_str()
            ),
        }
    }
}

impl Error for ContextLoadError {}

/// Nonblocking state exposed to the console.
#[derive(Clone, Debug)]
pub enum ContextLoadState {
    /// A bounded background decode is in progress.
    Loading,
    /// The sole admitted package is ready.
    Ready(Arc<LoadedContext>),
    /// Context is unavailable; replay and science remain usable.
    Unavailable(ContextLoadError),
}

impl ContextLoadState {
    /// Concise complete status for UI and accessibility surfaces.
    #[must_use]
    pub fn text(&self) -> String {
        match self {
            Self::Loading => "Offline context loading in background; no network access.".to_owned(),
            Self::Ready(loaded) => format!(
                "Offline context ready: {} {}; package {}\u{2026}; {} One decoded package cached; no network access.",
                loaded.identity.source_name,
                loaded.identity.data_version,
                short_hash(&loaded.identity.package_sha256),
                loaded.identity.attribution
            ),
            Self::Unavailable(error) => {
                format!("Offline context unavailable: {error}. Scientific map remains available.")
            }
        }
    }
}

#[derive(Clone, Default)]
struct Cancellation {
    cancelled: Arc<AtomicBool>,
}

impl Cancellation {
    fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    fn checkpoint(&self) -> Result<(), ContextLoadError> {
        if self.cancelled.load(Ordering::Acquire) {
            Err(ContextLoadError::Cancelled)
        } else {
            Ok(())
        }
    }
}

type LoadResult = Result<Arc<LoadedContext>, ContextLoadError>;

/// Bounded asynchronous owner of the bundled context decode.
pub struct ContextLoader {
    receiver: Receiver<LoadResult>,
    cancellation: Cancellation,
    state: ContextLoadState,
}

impl ContextLoader {
    /// Starts the one-shot load without blocking the UI thread.
    #[must_use]
    pub fn start(repaint: egui::Context) -> Self {
        let (sender, receiver) = sync_channel(1);
        let cancellation = Cancellation::default();
        let worker_cancellation = cancellation.clone();
        let worker = thread::Builder::new()
            .name("eew-map-context-loader".to_owned())
            .spawn(move || run_worker(sender, worker_cancellation, repaint));
        let state = match worker {
            Ok(handle) => {
                // Detach deliberately. Joining in `eframe::App::drop` would put
                // bounded JSON work back on the UI thread during shutdown.
                drop(handle);
                ContextLoadState::Loading
            }
            Err(_) => ContextLoadState::Unavailable(ContextLoadError::WorkerUnavailable),
        };
        Self {
            receiver,
            cancellation,
            state,
        }
    }

    /// Applies an available worker result without waiting.
    pub fn poll(&mut self) {
        if !matches!(self.state, ContextLoadState::Loading) {
            return;
        }
        match self.receiver.try_recv() {
            Ok(Ok(loaded)) => self.state = ContextLoadState::Ready(loaded),
            Ok(Err(error)) => self.state = ContextLoadState::Unavailable(error),
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                self.state = ContextLoadState::Unavailable(ContextLoadError::WorkerDisconnected);
            }
        }
    }

    /// Current nonblocking state.
    #[must_use]
    pub const fn state(&self) -> &ContextLoadState {
        &self.state
    }

    /// Clones the sole ready package handle, if available.
    #[must_use]
    pub fn ready(&self) -> Option<Arc<LoadedContext>> {
        match &self.state {
            ContextLoadState::Ready(loaded) => Some(Arc::clone(loaded)),
            ContextLoadState::Loading | ContextLoadState::Unavailable(_) => None,
        }
    }

    /// Cancels publication immediately. A late bounded decode result is ignored.
    pub fn cancel(&mut self) {
        self.cancellation.cancel();
        self.state = ContextLoadState::Unavailable(ContextLoadError::Cancelled);
    }
}

impl Drop for ContextLoader {
    fn drop(&mut self) {
        self.cancel();
    }
}

fn run_worker(sender: SyncSender<LoadResult>, cancellation: Cancellation, repaint: egui::Context) {
    let result = load_exact(
        BUNDLED_MANIFEST,
        BUNDLED_STYLE,
        BUNDLED_PACKAGE,
        &cancellation,
    )
    .map(Arc::new);
    if cancellation.checkpoint().is_ok() {
        drop(sender.try_send(result));
        repaint.request_repaint();
    }
}

fn load_exact(
    manifest_bytes: &[u8],
    style_bytes: &[u8],
    package_bytes: &[u8],
    cancellation: &Cancellation,
) -> Result<LoadedContext, ContextLoadError> {
    cancellation.checkpoint()?;
    let limits = ContextAdmissionLimits::new(
        manifest_bytes.len(),
        PACKAGE_BYTES,
        PACKAGE_BYTES,
        PACKAGE_FEATURES,
        PACKAGE_POINTS,
        PACKAGE_LABEL_CANDIDATES,
        PACKAGE_BYTES,
    )
    .map_err(|error| admission("policy", error))?;
    let policy = ContextAdmissionPolicy::new(
        "eew.context.quantized-json",
        1,
        "eew.context.muted",
        1,
        limits,
    )
    .map_err(|error| admission("policy", error))?;

    cancellation.checkpoint()?;
    let admitted = admit_context_manifest(manifest_bytes, &policy)
        .map_err(|error| admission("manifest admission", error))?;
    cancellation.checkpoint()?;
    let _style = verify_context_style_bytes(&admitted, style_bytes)
        .map_err(|error| admission("style verification", error))?;
    cancellation.checkpoint()?;
    let verified = verify_context_package_bytes(&admitted, package_bytes)
        .map_err(|error| admission("package verification", error))?;
    cancellation.checkpoint()?;
    let decoded = decode_quantized_context_package(&verified)
        .map_err(|error| admission("package decode", error))?;
    cancellation.checkpoint()?;

    let manifest = admitted.manifest();
    let identity = ContextIdentity {
        source_id: manifest.source.id.clone(),
        source_name: manifest.source.name.clone(),
        data_version: manifest.source.data_version.clone(),
        style_id: manifest.style.id.clone(),
        attribution: manifest.source.rights.attribution.clone(),
        package_sha256: decoded.receipt().package_sha256.clone(),
    };
    let receipt = ContextLoadReceipt {
        schema_version: CONTEXT_LOAD_RECEIPT_SCHEMA,
        manifest_sha256: admitted.receipt().manifest_sha256.clone(),
        style_sha256: manifest.style.definition_sha256.clone(),
        package_sha256: decoded.receipt().package_sha256.clone(),
        package_bytes: decoded.receipt().package_bytes,
        features: decoded.receipt().features,
        points: decoded.receipt().points,
        label_candidates: decoded.receipt().label_candidates,
        cache_entries: 1,
        network_access: false,
    };
    Ok(LoadedContext {
        decoded,
        identity,
        receipt,
    })
}

fn admission(stage: &'static str, error: ContextAdmissionError) -> ContextLoadError {
    ContextLoadError::Admission {
        stage,
        category: error.category(),
        detail: error.to_string(),
    }
}

fn short_hash(hash: &str) -> &str {
    hash.get(..8).unwrap_or(hash)
}

/// Complete bounded textual equivalent of the place-label plane.
///
/// Labels paint beneath science and can therefore be obscured by a scientific
/// surface. Calling them placements rather than visible pixels keeps that
/// ordering honest while still making every retained cartographic name
/// reachable without looking at the map.
pub(crate) fn label_accessibility_text(labels: &[ContextLabel]) -> String {
    if labels.is_empty() {
        return "no deterministic place-label placements in view".to_owned();
    }
    let names = labels
        .iter()
        .map(|label| label.text.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "{} deterministic place-label placements in view beneath science: {names}",
        labels.len()
    )
}

/// Every exact bundled place name, used to prove the client fonts can render
/// labels before a physical camera interaction makes any particular subset
/// visible.
#[cfg(test)]
pub(crate) fn bundled_place_names_for_tests() -> Result<Vec<String>, ContextLoadError> {
    let loaded = load_exact(
        BUNDLED_MANIFEST,
        BUNDLED_STYLE,
        BUNDLED_PACKAGE,
        &Cancellation::default(),
    )?;
    Ok(loaded
        .decoded
        .package()
        .layers
        .iter()
        .filter(|layer| layer.id == "places")
        .flat_map(|layer| &layer.features)
        .filter_map(|feature| feature.attributes.get("name")?.as_str())
        .map(str::to_owned)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn bundled_load_is_exact_bounded_and_network_free() -> Result<(), Box<dyn Error>> {
        let loaded = load_exact(
            BUNDLED_MANIFEST,
            BUNDLED_STYLE,
            BUNDLED_PACKAGE,
            &Cancellation::default(),
        )?;
        assert_eq!(loaded.receipt.package_bytes, PACKAGE_BYTES);
        assert_eq!(loaded.receipt.features, PACKAGE_FEATURES);
        assert_eq!(loaded.receipt.points, PACKAGE_POINTS);
        assert_eq!(loaded.receipt.label_candidates, PACKAGE_LABEL_CANDIDATES);
        assert_eq!(loaded.receipt.cache_entries, 1);
        assert!(!loaded.receipt.network_access);
        assert_eq!(loaded.identity.attribution, "Made with Natural Earth.");
        assert!(
            ContextLoadState::Ready(Arc::new(loaded))
                .text()
                .contains("no network access")
        );
        Ok(())
    }

    #[test]
    fn cancellation_before_admission_performs_no_decode() {
        let cancellation = Cancellation::default();
        cancellation.cancel();
        assert_eq!(
            load_exact(
                BUNDLED_MANIFEST,
                BUNDLED_STYLE,
                BUNDLED_PACKAGE,
                &cancellation,
            )
            .expect_err("cancelled load must not produce context"),
            ContextLoadError::Cancelled
        );
    }

    #[test]
    fn substituted_style_is_a_typed_integrity_failure() {
        let mut style = BUNDLED_STYLE.to_vec();
        style[0] ^= 1;
        let error = load_exact(
            BUNDLED_MANIFEST,
            &style,
            BUNDLED_PACKAGE,
            &Cancellation::default(),
        )
        .expect_err("style substitution must fail");
        assert!(matches!(
            error,
            ContextLoadError::Admission {
                stage: "style verification",
                category: ContextAdmissionErrorCategory::Integrity,
                ..
            }
        ));
    }

    #[test]
    fn asynchronous_loader_publishes_one_nonblocking_result() -> Result<(), Box<dyn Error>> {
        let mut loader = ContextLoader::start(egui::Context::default());
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while matches!(loader.state(), ContextLoadState::Loading)
            && std::time::Instant::now() < deadline
        {
            loader.poll();
            thread::yield_now();
        }
        let loaded = loader
            .ready()
            .ok_or("background context did not become ready")?;
        assert_eq!(loaded.receipt.cache_entries, 1);
        loader.poll();
        assert!(loader.ready().is_some());
        Ok(())
    }

    #[test]
    fn explicit_cancel_makes_a_late_result_unreachable() {
        let mut loader = ContextLoader::start(egui::Context::default());
        loader.cancel();
        loader.poll();
        assert!(loader.ready().is_none());
        assert!(matches!(
            loader.state(),
            ContextLoadState::Unavailable(ContextLoadError::Cancelled)
        ));
    }

    #[test]
    fn place_label_text_names_every_retained_label_in_render_order() {
        let labels = [
            ContextLabel {
                text: "Alpha".to_owned(),
                anchor: eew_viz::raster::Point::new(10.0, 20.0),
                bounds: eew_viz::layout::Rect::new(1.0, 2.0, 3.0, 4.0),
                source_feature_index: 7,
            },
            ContextLabel {
                text: "Beta".to_owned(),
                anchor: eew_viz::raster::Point::new(30.0, 40.0),
                bounds: eew_viz::layout::Rect::new(5.0, 6.0, 7.0, 8.0),
                source_feature_index: 9,
            },
        ];

        assert_eq!(
            label_accessibility_text(&labels),
            "2 deterministic place-label placements in view beneath science: Alpha, Beta"
        );
        assert_eq!(
            label_accessibility_text(&[]),
            "no deterministic place-label placements in view"
        );
    }

    #[test]
    fn bundled_place_name_probe_covers_every_declared_candidate() {
        let names = bundled_place_names_for_tests().expect("exact package");
        assert_eq!(
            names.len(),
            usize::try_from(PACKAGE_LABEL_CANDIDATES).unwrap()
        );
        assert!(names.iter().any(|name| name == "Los Angeles"));
        assert!(names.iter().any(|name| name == "København"));
    }
}
