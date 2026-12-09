//! Bounded capture of the actual native viewport for visual review.
//! No products or pixels are authored by this helper.

use std::{
    fs::{File, OpenOptions},
    io::Write,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use eew_protocol::{BackendMode, ProductEnvelope, ProductKind};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    client::{BackendView, Connection, now_timestamp},
    site_ui::VisibleArrival,
};

pub(crate) fn argument(name: &str) -> Option<String> {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == name {
            return args.next();
        }
    }
    None
}

const INCLUDE_PRIVATE_SITES: &str = "--screenshot-include-private-sites";
const SITE_ARRIVAL_FOCUS: &str = "site-arrivals";

pub(crate) fn include_private_sites(arguments: &[String]) -> Result<bool, &'static str> {
    let option = |name| {
        arguments
            .windows(2)
            .find(|pair| pair[0] == name)
            .map(|pair| pair[1].as_str())
    };
    let captures = option("--screenshot").is_some_and(|path| !path.starts_with("--"));
    let count = arguments
        .iter()
        .filter(|arg| arg.as_str() == INCLUDE_PRIVATE_SITES)
        .count();
    if count > 1 || (count == 1 && !captures) {
        return Err("--screenshot-include-private-sites requires one screenshot output path");
    }
    let site_arrival_focus = option("--screenshot-focus") == Some(SITE_ARRIVAL_FOCUS);
    if site_arrival_focus
        && (!captures
            || count == 0
            || option("--screenshot-view") != Some("sites")
            || !option("--screenshot-site")
                .is_some_and(|id| !id.is_empty() && !id.starts_with("--"))
            || arguments.iter().any(|arg| arg == "--screenshot-connection"))
    {
        return Err(
            "site-arrivals focus requires a private Sites capture and one selected site, without a connection trigger",
        );
    }
    let expects_private_data = arguments
        .iter()
        .any(|arg| matches!(arg.as_str(), "--screenshot-site" | "--screenshot-site-tab"))
        || arguments
            .windows(2)
            .any(|pair| pair[0] == "--screenshot-view" && pair[1] == "decisions");
    if captures && expects_private_data && count == 0 {
        return Err(
            "capturing site details or decision rows requires --screenshot-include-private-sites",
        );
    }
    Ok(count == 1)
}

/// The trace display filter a capture asks for: `--screenshot-display-filter`
/// with `2-5hz` for the band-pass or `ratio` for its short/long ratio.
///
/// Absent means unfiltered traces. Any other value, or the option outside a
/// screenshot run, is refused before launch rather than drawn unfiltered.
pub(crate) fn display_filter(
    arguments: &[String],
) -> Result<Option<eew_protocol::WaveformDisplayFilter>, &'static str> {
    let Some(position) = arguments
        .iter()
        .position(|arg| arg == "--screenshot-display-filter")
    else {
        return Ok(None);
    };
    let captures = arguments
        .windows(2)
        .any(|pair| pair[0] == "--screenshot" && !pair[1].starts_with("--"));
    match arguments.get(position + 1).map(String::as_str) {
        Some("2-5hz") if captures => Ok(Some(eew_protocol::WaveformDisplayFilter::BandPass2To5Hz)),
        Some("ratio") if captures => Ok(Some(
            eew_protocol::WaveformDisplayFilter::ShortLongRatio2To5Hz,
        )),
        _ => Err(
            "--screenshot-display-filter accepts 2-5hz or ratio with one screenshot output path",
        ),
    }
}

type ProductSet = Arc<[ProductEnvelope]>;

#[derive(Default)]
struct ShareableProducts {
    last: Option<(ProductSet, ProductSet)>,
}

impl ShareableProducts {
    fn view(&mut self, mut backend: Arc<BackendView>) -> Arc<BackendView> {
        if let Some((source, visible)) = &self.last
            && Arc::ptr_eq(source, &backend.products)
        {
            if !Arc::ptr_eq(visible, &backend.products) {
                Arc::make_mut(&mut backend).products = Arc::clone(visible);
            }
            return backend;
        }

        let original = Arc::clone(&backend.products);
        let visible = if original.iter().all(is_shareable_product) {
            Arc::clone(&original)
        } else {
            original
                .iter()
                .filter(|product| is_shareable_product(product))
                .cloned()
                .collect()
        };
        self.last = Some((original, Arc::clone(&visible)));
        if !Arc::ptr_eq(&visible, &backend.products) {
            Arc::make_mut(&mut backend).products = visible;
        }
        backend
    }
}

fn is_shareable_product(product: &ProductEnvelope) -> bool {
    !matches!(
        product.product_kind,
        ProductKind::MonitoredSiteState
            | ProductKind::SiteImpact
            | ProductKind::ExperimentalDecision
    ) && product.payload_schema_version != eew_backend::decision::DECISION_VIEW_SCHEMA
        && product.payload_schema_version != eew_backend::site::policy::current::SCHEMA
}

pub(crate) struct Capture {
    path: PathBuf,
    started: Instant,
    settled: u32,
    configured: bool,
    connection: Option<String>,
    saw_disconnect: bool,
    decision_focus: bool,
    site_arrival_target: Option<String>,
    shareable_products: Option<ShareableProducts>,
    pending: Option<Request>,
}

struct Request {
    backend: Arc<BackendView>,
    viewport: egui::ViewportId,
    token: egui::UserData,
    decision_rows: Option<Vec<Value>>,
    site_arrival: Option<VisibleArrival>,
    scope_stable: bool,
    request_clock: Option<Value>,
}

impl Request {
    fn matches(&self, event: &egui::Event) -> Option<Arc<egui::ColorImage>> {
        if let egui::Event::Screenshot {
            viewport_id,
            user_data,
            image,
        } = event
            && *viewport_id == self.viewport
            && *user_data == self.token
        {
            return Some(Arc::clone(image));
        }
        None
    }

    fn observe_frame(&mut self, backend: &BackendView, rows: Option<&[Value]>) {
        // Native wgpu can consume the screenshot command on a later frame.
        // Require the same coherent cut and fully clipped-in rows throughout.
        self.scope_stable &= self.same_current_peer(backend)
            && self.backend.sequence == backend.sequence
            && self.decision_rows.as_deref() == rows;
    }

    fn observe_site_arrival(&mut self, backend: &BackendView, row: Option<&VisibleArrival>) {
        self.scope_stable &= self.same_current_peer(backend)
            && signed_live_site(backend)
            && self.site_arrival.is_some()
            && self.site_arrival.as_ref() == row;
    }

    fn same_current_peer(&self, backend: &BackendView) -> bool {
        self.backend.connection.is_current()
            && backend.connection.is_current()
            && self.backend.service_instance_id.is_some()
            && self.backend.service_instance_id == backend.service_instance_id
            && self.backend.stream_epoch.is_some()
            && self.backend.stream_epoch == backend.stream_epoch
            && self.backend.authentication_sha256 == backend.authentication_sha256
    }
}

fn signed_live_site(backend: &BackendView) -> bool {
    backend.connection.is_current()
        && backend.mode == Some(BackendMode::LiveShadow)
        && backend.authentication_sha256.is_some()
        && backend.service_instance_id.is_some()
        && backend.stream_epoch.is_some()
}

impl Capture {
    pub(crate) fn from_arguments(include_private_sites: bool) -> Option<Self> {
        let site_arrival_target = (include_private_sites
            && argument("--screenshot-focus").as_deref() == Some(SITE_ARRIVAL_FOCUS))
        .then(|| argument("--screenshot-site"))
        .flatten();
        argument("--screenshot").map(|path| Self {
            path: path.into(),
            started: Instant::now(),
            settled: 0,
            configured: false,
            connection: argument("--screenshot-connection"),
            saw_disconnect: false,
            decision_focus: argument("--screenshot-view").as_deref() == Some("decisions"),
            site_arrival_target,
            shareable_products: (!include_private_sites).then(ShareableProducts::default),
            pending: None,
        })
    }

    pub(crate) const fn omits_private_sites(&self) -> bool {
        self.shareable_products.is_some()
    }

    pub(crate) fn backend_view(&mut self, backend: Arc<BackendView>) -> Arc<BackendView> {
        match &mut self.shareable_products {
            Some(products) => products.view(backend),
            None => backend,
        }
    }

    pub(crate) const fn decision_focus(&self) -> bool {
        self.decision_focus
    }

    pub(crate) fn site_arrival_target(&self) -> Option<&str> {
        self.site_arrival_target.as_deref()
    }

    /// Loss is observed from the real client, never a substituted product view.
    /// A missing field during loss is a valid picture, so only context loading
    /// and the requested connection condition gate these captures.
    pub(crate) fn ready(&mut self, ordinary: bool, context: bool, backend: &BackendView) -> bool {
        self.saw_disconnect |= matches!(backend.connection, Connection::Disconnected { .. });
        if self.site_arrival_target.is_some() {
            return signed_live_site(backend);
        }
        let context = context || self.decision_focus;
        match self.connection.as_deref() {
            None if self.decision_focus => backend.connection.is_current(),
            None => ordinary,
            Some("lost") => context && self.saw_disconnect && !backend.connection.is_current(),
            Some("reconnected") => {
                context && self.saw_disconnect && backend.connection.is_current()
            }
            Some(_) => false,
        }
    }

    /// Apply presentation-only capture selections once the real backend cut
    /// and context are ready, before spending the settled-frame budget.
    pub(crate) fn take_setup(&mut self, ready: bool) -> bool {
        if !ready || self.configured {
            return false;
        }
        self.configured = true;
        true
    }

    pub(crate) fn update(
        &mut self,
        ctx: &egui::Context,
        ready: bool,
        backend: &Arc<BackendView>,
        decision_rows: Option<Vec<Value>>,
        site_arrival: Option<VisibleArrival>,
    ) {
        if ctx.will_discard() {
            return;
        }
        let screenshot = self.pending.as_mut().and_then(|request| {
            if self.decision_focus {
                request.observe_frame(backend, decision_rows.as_deref());
            } else if self.site_arrival_target.is_some() {
                request.observe_site_arrival(backend, site_arrival.as_ref());
            }
            ctx.input(|input| input.events.iter().find_map(|event| request.matches(event)))
        });
        if let Some(image) = screenshot {
            let readback_clock = (self.decision_focus || self.site_arrival_target.is_some())
                .then(|| self.clock_reading());
            let result = if self
                .pending
                .as_ref()
                .is_some_and(|request| request.site_arrival.is_some() && !request.scope_stable)
            {
                Err(std::io::Error::other("site arrival changed during renderer readback").into())
            } else {
                self.write(&image)
            };
            let requested = self.pending.as_ref().map(|request| &request.backend);
            let mut receipt = json!({"screenshot": self.path, "size": image.size,
                "result": result.as_ref().err().map(ToString::to_string),
                "observed_disconnect": self.saw_disconnect,
                "backend_at_screenshot_request": {
                    "service_instance_id": requested.and_then(|v| v.service_instance_id.as_ref()),
                    "stream_epoch": requested.and_then(|v| v.stream_epoch.as_ref()),
                    "sequence": requested.map(|v| v.sequence),
                    "connection": requested.map(|v| v.connection.label()),
                    "mode": requested.and_then(|v| v.mode),
                    "replay_position_s": requested.and_then(|v| v.position_s()),
                    "product_count": requested.map(|v| v.products.len()),
                },
                "monitored_site_data": if self.omits_private_sites() {
                    "omitted"
                } else {
                    "may_include_exact_coordinates"
                },
                "evidence_class": "inspection/demo; actual native wgpu viewport"});
            if self.decision_focus {
                let png_digest = result.is_ok().then(|| self.png_digest()).flatten();
                receipt["decision_observation"] =
                    self.decision_observation(backend, readback_clock.as_ref(), png_digest);
            } else if self.site_arrival_target.is_some() {
                let png_digest = result.is_ok().then(|| self.png_digest()).flatten();
                receipt["site_arrival_observation"] =
                    self.site_arrival_observation(backend, readback_clock.as_ref(), png_digest);
            }
            let _written = writeln!(std::io::stdout(), "{receipt}");
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        } else if self.started.elapsed() > Duration::from_secs(30) {
            let _written = writeln!(
                std::io::stderr(),
                "Native screenshot timed out: {}",
                self.path.display()
            );
            if self.decision_focus {
                let receipt = json!({
                    "screenshot": self.path,
                    "result": "renderer readback timed out",
                    "decision_observation": self.decision_observation(backend, None, None),
                });
                let _written = writeln!(std::io::stdout(), "{receipt}");
            } else if self.site_arrival_target.is_some() {
                let receipt = json!({
                    "screenshot": self.path,
                    "result": "site arrival visibility or renderer readback timed out",
                    "site_arrival_observation": self.site_arrival_observation(backend, None, None),
                });
                let _written = writeln!(std::io::stdout(), "{receipt}");
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        } else {
            self.settled = if ready {
                self.settled.saturating_add(1)
            } else {
                0
            };
            let matches_site = self.site_arrival_target.as_deref().is_none_or(|target| {
                site_arrival
                    .as_ref()
                    .is_some_and(|row| row.site_id.as_str() == target)
            });
            if self.settled >= 30 && self.pending.is_none() && matches_site {
                let token = egui::UserData::new(());
                self.pending = Some(Request {
                    backend: Arc::clone(backend),
                    viewport: ctx.viewport_id(),
                    token: token.clone(),
                    decision_rows,
                    site_arrival,
                    scope_stable: true,
                    request_clock: (self.decision_focus || self.site_arrival_target.is_some())
                        .then(|| self.clock_reading()),
                });
                ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(token));
            }
            ctx.request_repaint();
        }
    }

    fn clock_reading(&self) -> Value {
        json!({
            "at_utc": now_timestamp().ok(),
            "utc_clock": eew_protocol::BackendUtcClockEvidence::host_unqualified(),
            "monotonic_since_capture_start_nanos": u64::try_from(self.started.elapsed().as_nanos()).ok(),
        })
    }

    fn png_digest(&self) -> Option<String> {
        let mut hasher = Sha256::new();
        std::io::copy(&mut File::open(&self.path).ok()?, &mut hasher).ok()?;
        Some(format!("{:x}", hasher.finalize()))
    }

    fn decision_observation(
        &self,
        backend: &BackendView,
        readback_clock: Option<&Value>,
        png_digest: Option<String>,
    ) -> Value {
        let request = self.pending.as_ref();
        let rows = request
            .and_then(|r| r.decision_rows.as_deref())
            .unwrap_or_default();
        let unavailable = if readback_clock.is_none() {
            Some("renderer_readback_unavailable")
        } else if png_digest.is_none() {
            Some("retained_image_unavailable")
        } else if request.is_none_or(|r| !r.scope_stable) {
            Some("decision_view_changed_during_readback")
        } else if rows.is_empty() {
            Some("no_decision_row_within_viewport")
        } else {
            None
        };
        let transport_view = request.map_or(backend, |request| request.backend.as_ref());
        json!({
            "state": if unavailable.is_none() { "decision_rows_in_renderer_readback" } else { "unavailable" },
            "unavailable_reason": unavailable,
            "rows": if unavailable.is_none() { rows } else { &[] },
            "png_sha256": png_digest,
            "request_clock": request.and_then(|r| r.request_clock.as_ref()),
            "readback_clock": readback_clock,
            "latest_local_validation": transport_view.latest_message_transit,
            "development_sender_sha256": transport_view.authentication_sha256,
            "display_observation": "unavailable",
            "display_unavailable_reason": "physical_display_not_instrumented",
            "warning_capability": false,
        })
    }

    fn site_arrival_observation(
        &self,
        backend: &BackendView,
        readback_clock: Option<&Value>,
        png_digest: Option<String>,
    ) -> Value {
        let request = self.pending.as_ref();
        let unavailable = match request {
            None => Some("no_current_signed_site_arrival_in_viewport"),
            Some(_) if readback_clock.is_none() => Some("renderer_readback_unavailable"),
            Some(request) if !request.scope_stable => Some("site_arrival_changed_during_readback"),
            Some(_) if png_digest.is_none() => Some("retained_image_unavailable"),
            Some(_) => None,
        };
        let transport_view = request.map_or(backend, |request| request.backend.as_ref());
        json!({
            "state": if unavailable.is_none() { "site_arrival_in_renderer_readback" } else { "unavailable" },
            "unavailable_reason": unavailable,
            "row": if unavailable.is_none() { request.and_then(|request| request.site_arrival.as_ref()) } else { None },
            "png_sha256": png_digest,
            "request_clock": request.and_then(|request| request.request_clock.as_ref()),
            "readback_clock": readback_clock,
            "backend_sequence_at_readback": readback_clock.map(|_| backend.sequence),
            "development_sender_sha256": transport_view.authentication_sha256,
            "display_observation": "unavailable",
            "display_unavailable_reason": "physical_display_not_instrumented",
            "warning_capability": false,
        })
    }

    fn write(&self, image: &egui::ColorImage) -> Result<(), Box<dyn std::error::Error>> {
        let output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&self.path)?;
        let mut encoder = png::Encoder::new(
            output,
            u32::try_from(image.size[0])?,
            u32::try_from(image.size[1])?,
        );
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let pixels: Vec<_> = image
            .pixels
            .iter()
            .flat_map(egui::Color32::to_srgba_unmultiplied)
            .collect();
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&pixels)?;
        writer.finish()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn capture(condition: &str) -> Capture {
        Capture {
            path: PathBuf::new(),
            started: Instant::now(),
            settled: 0,
            configured: false,
            connection: Some(condition.to_owned()),
            saw_disconnect: false,
            decision_focus: false,
            site_arrival_target: None,
            shareable_products: Some(ShareableProducts::default()),
            pending: None,
        }
    }

    #[test]
    fn private_screenshot_options_require_an_explicit_capture() {
        let check = |arguments: &[&str]| {
            include_private_sites(
                &arguments
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>(),
            )
        };
        assert_eq!(check(&["--screenshot", "map.png"]), Ok(false));
        assert!(check(&[INCLUDE_PRIVATE_SITES]).is_err());
        assert!(check(&["--screenshot", INCLUDE_PRIVATE_SITES]).is_err());
        assert!(
            check(&[
                "--screenshot",
                INCLUDE_PRIVATE_SITES,
                "--screenshot",
                "map.png"
            ])
            .is_err()
        );
        assert!(
            check(&[
                "--screenshot",
                "watch.png",
                "--screenshot-view",
                "watch",
                "--screenshot-site",
                "site.one"
            ])
            .is_err()
        );
        assert!(check(&["--screenshot", "view.png", "--screenshot-view", "decisions"]).is_err());
        assert_eq!(
            check(&[
                "--screenshot",
                "private.png",
                "--screenshot-view",
                "watch",
                "--screenshot-site",
                "site.one",
                INCLUDE_PRIVATE_SITES
            ]),
            Ok(true),
        );
    }

    #[test]
    fn capture_display_filter_is_explicit() {
        let parse = |args: &[&str]| {
            display_filter(&args.iter().map(ToString::to_string).collect::<Vec<_>>())
        };
        assert_eq!(parse(&["--screenshot", "a.png"]), Ok(None));
        assert_eq!(
            parse(&[
                "--screenshot",
                "a.png",
                "--screenshot-display-filter",
                "2-5hz"
            ]),
            Ok(Some(eew_protocol::WaveformDisplayFilter::BandPass2To5Hz)),
        );
        assert!(
            parse(&[
                "--screenshot",
                "a.png",
                "--screenshot-display-filter",
                "1-5hz"
            ])
            .is_err()
        );
        assert_eq!(
            parse(&[
                "--screenshot",
                "a.png",
                "--screenshot-display-filter",
                "ratio"
            ]),
            Ok(Some(
                eew_protocol::WaveformDisplayFilter::ShortLongRatio2To5Hz
            )),
        );
        assert!(parse(&["--screenshot", "a.png", "--screenshot-display-filter"]).is_err());
        assert!(parse(&["--screenshot-display-filter", "2-5hz"]).is_err());
    }

    #[test]
    fn signed_site_arrival_capture_requires_explicit_private_selection() {
        let args = [
            "--screenshot",
            "review.png",
            "--screenshot-view",
            "sites",
            "--screenshot-site",
            "site.authored",
            "--screenshot-focus",
            SITE_ARRIVAL_FOCUS,
        ];
        let mut args = args.map(ToString::to_string).to_vec();
        assert!(include_private_sites(&args).is_err());
        args.push(INCLUDE_PRIVATE_SITES.to_owned());
        assert_eq!(include_private_sites(&args), Ok(true));
        args[3] = "map".to_owned();
        assert!(include_private_sites(&args).is_err());
        args[3] = "sites".to_owned();
        args[5] = "--other".to_owned();
        assert!(include_private_sites(&args).is_err());
    }

    #[test]
    fn signed_site_arrival_capture_withholds_changed_or_lost_rows() {
        let mut capture = capture("unused");
        capture.connection = None;
        capture.shareable_products = None;
        capture.site_arrival_target = Some("site.authored".to_owned());
        let mut backend = BackendView {
            mode: Some(BackendMode::LiveShadow),
            connection: Connection::Compatible,
            service_instance_id: Some("service.authored".to_owned()),
            stream_epoch: Some("epoch.authored".to_owned()),
            sequence: 20,
            ..Default::default()
        };
        assert!(!capture.ready(true, true, &backend));
        backend.authentication_sha256 =
            Some(eew_protocol::Sha256Hex::parse(&"a".repeat(64)).expect("key pin"));
        assert!(capture.ready(false, false, &backend));

        let row = VisibleArrival {
            site_id: eew_protocol::OpaqueId::new("site", "site.authored").expect("site ID"),
            site_revision: eew_protocol::Revision::FIRST,
            product_id: eew_protocol::OpaqueId::new("product", "site.arrivals")
                .expect("product ID"),
            product_revision: eew_protocol::Revision::FIRST,
            original_source: eew_products::site_arrival::OriginalParent {
                product_id: "authored.source".to_owned(),
                revision: 2,
                schema: "eew.product.source-revision/3".to_owned(),
                envelope_sha256: "b".repeat(64),
                expiry_monotonic: Some(eew_domain::MonotonicTimestamp::from_nanos(500)),
            },
            p_sensitivity_s: [2.75, 3.0, 3.25],
            s_sensitivity_s: [4.0, 4.5, 5.0],
        };
        let request = || Request {
            backend: Arc::new(backend.clone()),
            viewport: egui::ViewportId::ROOT,
            token: egui::UserData::new(()),
            decision_rows: None,
            site_arrival: Some(row.clone()),
            scope_stable: true,
            request_clock: None,
        };
        let clock = capture.clock_reading();
        let observation = |capture: &Capture, backend: &BackendView| {
            capture.site_arrival_observation(backend, Some(&clock), Some("c".repeat(64)))
        };
        let mut next = backend.clone();
        next.sequence += 1;
        let mut stable = request();
        stable.observe_site_arrival(&next, Some(&row));
        capture.pending = Some(stable);
        let evident = observation(&capture, &next);
        assert_eq!(evident["state"], "site_arrival_in_renderer_readback");
        assert_eq!(evident["row"], json!(row));
        assert_eq!(evident["backend_sequence_at_readback"], next.sequence);
        assert_eq!(evident["warning_capability"], false);

        let updated_site = VisibleArrival {
            site_revision: row.site_revision.next().expect("site revision"),
            ..row.clone()
        };
        let updated_product = VisibleArrival {
            product_revision: row.product_revision.next().expect("product revision"),
            ..row.clone()
        };
        let changed_values = VisibleArrival {
            s_sensitivity_s: [4.1, 4.6, 5.1],
            ..row.clone()
        };
        let lost = BackendView {
            connection: Connection::Disconnected {
                since: Instant::now(),
            },
            ..next.clone()
        };
        let replacement = BackendView {
            stream_epoch: Some("epoch.reconnected".to_owned()),
            ..next.clone()
        };
        for (cut, rendered) in [
            (&next, Some(&updated_site)),
            (&next, Some(&updated_product)),
            (&next, Some(&changed_values)),
            (&next, None),
            (&lost, Some(&row)),
            (&replacement, Some(&row)),
        ] {
            let mut interrupted = request();
            interrupted.observe_site_arrival(cut, rendered);
            interrupted.observe_site_arrival(&next, Some(&row));
            capture.pending = Some(interrupted);
            let withheld = observation(&capture, &next);
            assert_eq!(
                withheld["unavailable_reason"],
                "site_arrival_changed_during_readback"
            );
            assert!(withheld["row"].is_null());
        }
    }

    #[test]
    fn shareable_capture_omits_private_products_without_mutating_the_client() {
        let science = crate::projection::bundled_envelopes_for_tests(0);
        assert!(!science.is_empty());
        let mut products = science.clone();
        for kind in [
            ProductKind::MonitoredSiteState,
            ProductKind::SiteImpact,
            ProductKind::ExperimentalDecision,
            ProductKind::DiagnosticEvent,
        ] {
            let mut private = science[0].clone();
            private.product_kind = kind;
            private.payload = json!({"site": "private home", "latitude": 35.12345});
            if kind == ProductKind::DiagnosticEvent {
                private.payload_schema_version =
                    eew_backend::decision::DECISION_VIEW_SCHEMA.to_owned();
            }
            products.push(private);
        }
        let mut current_decision = products
            .last()
            .expect("private bookkeeping payload")
            .clone();
        use eew_backend::site::policy::current::{SCHEMA, WATCH_REGISTRY_LINEAGE};
        let registry_marker = eew_protocol::LineageReference {
            kind: eew_protocol::LineageKind::Configuration,
            id: eew_protocol::OpaqueId::new("registry marker", WATCH_REGISTRY_LINEAGE)
                .expect("fixture"),
            sha256: Some(eew_protocol::Sha256Hex::from_content_hash(
                eew_domain::ContentHash::from_bytes([7; 32]),
            )),
        };
        current_decision.payload_schema_version = SCHEMA.to_owned();
        current_decision.lineage.push(registry_marker.clone());
        products.push(current_decision);
        let original = Arc::new(BackendView {
            products: products.into(),
            sequence: 7,
            ..BackendView::default()
        });
        let mut capture = capture("lost");
        let shareable = capture.backend_view(Arc::clone(&original));
        assert_eq!(shareable.products.as_ref(), science.as_slice());
        assert_eq!(shareable.sequence, 7);
        assert_eq!(original.products.len(), science.len() + 5);
        assert!(
            original
                .products
                .last()
                .is_some_and(|product| product.lineage.contains(&registry_marker))
        );
        let next = Arc::new(BackendView {
            sequence: 8,
            ..original.as_ref().clone()
        });
        let next = capture.backend_view(next);
        assert_eq!(next.sequence, 8);
        assert!(Arc::ptr_eq(&shareable.products, &next.products));

        capture.shareable_products = None;
        assert!(Arc::ptr_eq(
            &original,
            &capture.backend_view(Arc::clone(&original))
        ));
    }

    #[test]
    fn loss_capture_requires_an_observed_disconnect_and_allows_retry_intervals() {
        let mut capture = capture("lost");
        let mut backend = BackendView::default();
        assert!(!capture.ready(true, true, &backend));
        backend.connection = Connection::Compatible;
        assert!(!capture.ready(true, true, &backend));
        backend.connection = Connection::Disconnected {
            since: Instant::now(),
        };
        assert!(capture.ready(false, true, &backend));
        backend.connection = Connection::Connecting;
        assert!(capture.ready(false, true, &backend));
        assert!(!capture.ready(false, false, &backend));
    }

    #[test]
    fn reconnect_capture_waits_for_loss_then_a_coherent_real_view() {
        let mut capture = capture("reconnected");
        let mut backend = BackendView {
            connection: Connection::Compatible,
            ..Default::default()
        };
        assert!(!capture.ready(true, true, &backend));
        backend.connection = Connection::Disconnected {
            since: Instant::now(),
        };
        assert!(!capture.ready(true, true, &backend));
        backend.connection = Connection::Resnapshotting;
        assert!(!capture.ready(true, true, &backend));
        backend.connection = Connection::Compatible;
        assert!(capture.ready(false, true, &backend));
    }

    #[test]
    fn decision_screenshot_keeps_transport_readback_and_display_evidence_distinct() {
        let mut capture = capture("lost");
        capture.connection = None;
        capture.decision_focus = true;
        assert!(!capture.ready(true, true, &BackendView::default()));

        let utc =
            eew_protocol::ProtocolTimestamp::parse("2026-08-20T00:00:00Z").expect("valid UTC");
        let mut backend = BackendView {
            connection: Connection::Compatible,
            service_instance_id: Some("service.authored".to_owned()),
            stream_epoch: Some("stream.authored".to_owned()),
            sequence: 4,
            latest_message_transit: Some(eew_protocol::MessageTransitTiming::current_unavailable(
                eew_protocol::OpaqueId::new("message", "observed.message").expect("valid message"),
                utc,
                utc,
            )),
            ..Default::default()
        };
        assert!(capture.ready(false, false, &backend));
        let rows = vec![json!({"identity":{"revision":2}})];
        let token = egui::UserData::new(());
        let request_clock = capture.clock_reading();
        capture.pending = Some(Request {
            backend: Arc::new(backend.clone()),
            viewport: egui::ViewportId::ROOT,
            token: token.clone(),
            decision_rows: Some(rows.clone()),
            site_arrival: None,
            scope_stable: true,
            request_clock: Some(request_clock.clone()),
        });
        let image = Arc::new(egui::ColorImage::filled([2, 2], egui::Color32::BLACK));
        let event = |viewport_id, user_data| egui::Event::Screenshot {
            viewport_id,
            user_data,
            image: Arc::clone(&image),
        };
        let request = capture.pending.as_mut().expect("pending request");
        assert!(
            request
                .matches(&event(egui::ViewportId::ROOT, egui::UserData::new(())))
                .is_none()
        );
        assert!(
            request
                .matches(&event(
                    egui::ViewportId::from_hash_of("other"),
                    token.clone()
                ))
                .is_none()
        );
        assert!(
            request
                .matches(&event(egui::ViewportId::ROOT, token))
                .is_some()
        );
        request.observe_frame(&backend, Some(&rows));

        let transport_only = capture.decision_observation(&backend, None, None);
        assert_eq!(
            transport_only["unavailable_reason"],
            "renderer_readback_unavailable"
        );
        assert_eq!(transport_only["rows"], json!([]));
        assert_eq!(
            transport_only["latest_local_validation"]["message_id"],
            "observed.message"
        );

        let readback_clock = capture.clock_reading();
        let observe = |capture: &Capture, backend: &BackendView| {
            capture.decision_observation(backend, Some(&readback_clock), Some("a".repeat(64)))
        };
        let captured = observe(&capture, &backend);
        assert_eq!(captured["state"], "decision_rows_in_renderer_readback");
        assert_eq!(captured["rows"], json!(rows));
        assert_eq!(captured["display_observation"], "unavailable");
        assert_eq!(captured["warning_capability"], false);
        assert_eq!(captured["request_clock"], request_clock);
        assert_eq!(
            captured["readback_clock"]["utc_clock"]["quality"],
            "host_unqualified"
        );
        assert!(
            captured["readback_clock"]["utc_clock"]
                .get("uncertainty")
                .is_none()
        );

        let unretained = capture.decision_observation(&backend, Some(&readback_clock), None);
        assert_eq!(
            unretained["unavailable_reason"],
            "retained_image_unavailable"
        );
        backend.sequence += 1;
        let request = capture.pending.as_mut().expect("pending request");
        request.observe_frame(&backend, Some(&rows));
        backend.sequence -= 1;
        request.observe_frame(&backend, Some(&rows));
        let changed = observe(&capture, &backend);
        assert_eq!(
            changed["unavailable_reason"],
            "decision_view_changed_during_readback"
        );
        assert_eq!(changed["rows"], json!([]));

        let request = capture.pending.as_mut().expect("pending request");
        request.scope_stable = true;
        request.decision_rows = Some(Vec::new());
        let empty = observe(&capture, &backend);
        assert_eq!(
            empty["unavailable_reason"],
            "no_decision_row_within_viewport"
        );
        assert_eq!(empty["rows"], json!([]));
    }
}
