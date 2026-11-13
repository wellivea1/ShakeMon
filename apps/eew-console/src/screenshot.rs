//! Bounded capture of the actual native viewport for visual review.
//! No products or pixels are authored by this helper.

use std::{
    fs::OpenOptions,
    io::Write,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use crate::client::{BackendView, Connection};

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
    requested: bool,
    configured: bool,
    connection: Option<String>,
    saw_disconnect: bool,
    requested_backend: Option<Arc<BackendView>>,
}

impl Capture {
    pub(crate) fn from_arguments() -> Option<Self> {
        argument("--screenshot").map(|path| Self {
            path: path.into(),
            started: Instant::now(),
            settled: 0,
            requested: false,
            configured: false,
            connection: argument("--screenshot-connection"),
            saw_disconnect: false,
            requested_backend: None,
        })
    }

    /// Loss is observed from the real client, never a substituted product view.
    /// A missing field during loss is a valid picture, so only context loading
    /// and the requested connection condition gate these captures.
    pub(crate) fn ready(&mut self, ordinary: bool, context: bool, backend: &BackendView) -> bool {
        self.saw_disconnect |= matches!(backend.connection, Connection::Disconnected { .. });
        match self.connection.as_deref() {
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

    pub(crate) fn update(&mut self, ctx: &egui::Context, ready: bool, backend: &Arc<BackendView>) {
        let screenshot = ctx.input(|input| {
            input.events.iter().find_map(|event| {
                if let egui::Event::Screenshot { image, .. } = event {
                    Some(image.clone())
                } else {
                    None
                }
            })
        });
        if let Some(image) = screenshot {
            let result = self.write(&image);
            let requested = self.requested_backend.as_ref();
            let receipt = serde_json::json!({"screenshot": self.path, "size": image.size,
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
            let _written = writeln!(std::io::stdout(), "{receipt}");
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        } else if self.started.elapsed() > Duration::from_secs(30) {
            let _written = writeln!(
                std::io::stderr(),
                "Native screenshot timed out: {}",
                self.path.display()
            );
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        } else {
            self.settled = if ready {
                self.settled.saturating_add(1)
            } else {
                0
            };
            if self.settled >= 30 && !self.requested {
                self.requested = true;
                self.requested_backend = Some(Arc::clone(backend));
                ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
            }
            ctx.request_repaint();
        }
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
        encoder.write_header()?.write_image_data(&pixels)?;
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
            requested: false,
            configured: false,
            connection: Some(condition.to_owned()),
            saw_disconnect: false,
            requested_backend: None,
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
}
