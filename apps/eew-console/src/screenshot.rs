//! Bounded capture of the actual native viewport for visual review.
//! No products or pixels are authored by this helper.

use std::{
    fs::OpenOptions,
    io::Write,
    path::PathBuf,
    time::{Duration, Instant},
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

pub(crate) struct Capture {
    path: PathBuf,
    started: Instant,
    settled: u32,
    requested: bool,
    configured: bool,
}

impl Capture {
    pub(crate) fn from_arguments() -> Option<Self> {
        argument("--screenshot").map(|path| Self {
            path: path.into(),
            started: Instant::now(),
            settled: 0,
            requested: false,
            configured: false,
        })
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

    pub(crate) fn update(&mut self, ctx: &egui::Context, ready: bool) {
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
            let receipt = serde_json::json!({"screenshot": self.path, "size": image.size,
                "result": result.as_ref().err().map(ToString::to_string),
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
