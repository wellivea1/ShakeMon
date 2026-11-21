//! Bounded capture of the actual native viewport for visual review.
//! No products or pixels are authored by this helper.

use std::{
    fs::{File, OpenOptions},
    io::Write,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::client::{BackendView, Connection, now_timestamp};

pub(crate) fn argument(name: &str) -> Option<String> {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == name {
            return args.next();
        }
    }
    None
}

pub(crate) struct Capture {
    path: PathBuf,
    started: Instant,
    settled: u32,
    configured: bool,
    connection: Option<String>,
    saw_disconnect: bool,
    decision_focus: bool,
    pending: Option<Request>,
}

struct Request {
    backend: Arc<BackendView>,
    viewport: egui::ViewportId,
    token: egui::UserData,
    decision_rows: Option<Vec<Value>>,
    scope_stable: bool,
    decision_request_clock: Option<Value>,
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
        self.scope_stable &= self.backend.connection.is_current()
            && backend.connection.is_current()
            && self.backend.service_instance_id.is_some()
            && self.backend.service_instance_id == backend.service_instance_id
            && self.backend.stream_epoch.is_some()
            && self.backend.stream_epoch == backend.stream_epoch
            && self.backend.sequence == backend.sequence
            && self.backend.authentication_sha256 == backend.authentication_sha256
            && self.decision_rows.as_deref() == rows;
    }
}

impl Capture {
    pub(crate) fn from_arguments() -> Option<Self> {
        argument("--screenshot").map(|path| Self {
            path: path.into(),
            started: Instant::now(),
            settled: 0,
            configured: false,
            connection: argument("--screenshot-connection"),
            saw_disconnect: false,
            decision_focus: argument("--screenshot-view").as_deref() == Some("decisions"),
            pending: None,
        })
    }

    pub(crate) const fn decision_focus(&self) -> bool {
        self.decision_focus
    }

    /// Loss is observed from the real client, never a substituted product view.
    /// A missing field during loss is a valid picture, so only context loading
    /// and the requested connection condition gate these captures.
    pub(crate) fn ready(&mut self, ordinary: bool, context: bool, backend: &BackendView) -> bool {
        self.saw_disconnect |= matches!(backend.connection, Connection::Disconnected { .. });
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
    ) {
        if ctx.will_discard() {
            return;
        }
        let screenshot = self.pending.as_mut().and_then(|request| {
            if self.decision_focus {
                request.observe_frame(backend, decision_rows.as_deref());
            }
            ctx.input(|input| input.events.iter().find_map(|event| request.matches(event)))
        });
        if let Some(image) = screenshot {
            let readback_clock = self.decision_focus.then(|| self.clock_reading());
            let result = self.write(&image);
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
                "evidence_class": "inspection/demo; actual native wgpu viewport"});
            if self.decision_focus {
                let png_digest = result.is_ok().then(|| self.png_digest()).flatten();
                receipt["decision_observation"] =
                    self.decision_observation(backend, readback_clock.as_ref(), png_digest);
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
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        } else {
            self.settled = if ready {
                self.settled.saturating_add(1)
            } else {
                0
            };
            if self.settled >= 30 && self.pending.is_none() {
                let token = egui::UserData::new(());
                self.pending = Some(Request {
                    backend: Arc::clone(backend),
                    viewport: ctx.viewport_id(),
                    token: token.clone(),
                    decision_rows,
                    scope_stable: true,
                    decision_request_clock: self.decision_focus.then(|| self.clock_reading()),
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
            "request_clock": request.and_then(|r| r.decision_request_clock.as_ref()),
            "readback_clock": readback_clock,
            "latest_local_validation": transport_view.latest_message_transit,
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
            pending: None,
        }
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
            scope_stable: true,
            decision_request_clock: Some(request_clock.clone()),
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
