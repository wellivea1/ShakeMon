//! Read-only journal inspection via the sibling daemon's existing verifier.

use std::{
    borrow::Cow,
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::Stdio,
    sync::mpsc,
    thread::{self, JoinHandle},
    time::Duration,
};

use eew_domain::UtcTimestamp;
use eew_products::{
    arrival::{ArrivalField, Phase},
    geometry::GeoPoint,
    local_magnitude::{SOURCE_MAGNITUDE_SCHEMA, SourceMagnitudeObservation},
    source_v2::{LiveSourceTiming, SourceRevisionV2},
};
use eew_protocol::{LineageKind, ProductEnvelope, ProductKind, ProtocolTimestamp, Sha256Hex};
use eew_viz::{camera::DisplayTransform, layout::Rect, raster::Point, tokens::neutral};
use egui::Ui;
use serde_json::Value;
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
    sync::oneshot,
};

use crate::{
    event_view::{SourceDetails, magnitude_label},
    field_ui::{NativeField, inspect_native_field, native_cell_picker},
    theme::{field, note, paint, stacked_field},
};

const READ_DEADLINE: Duration = Duration::from_secs(30);
const MAX_REPLY_BYTES: usize = 16 * 1024 * 1024;
const MAX_ERROR_BYTES: usize = 64 * 1024;

#[derive(Default)]
pub(super) struct Inspector {
    open: bool,
    draft: Draft,
    state: State,
}

#[derive(Default)]
struct Draft {
    result: String,
    result_sha: String,
    finalization_sha: String,
    processing: String,
    ordinal: String,
}

struct Query {
    result: PathBuf,
    result_sha: Sha256Hex,
    finalization_sha: Sha256Hex,
    processing: u64,
    ordinal: Option<u64>,
}

impl Draft {
    fn query(&self) -> Result<Query, String> {
        if self.result.trim().is_empty() {
            return Err("Enter the stopped regional result.json path.".to_owned());
        }
        // Use a path argument even when a relative filename begins with a dash.
        let result = std::path::absolute(&self.result).map_err(|error| error.to_string())?;
        let result_sha = Sha256Hex::parse(&self.result_sha)
            .map_err(|error| format!("Result SHA-256 · {error}"))?;
        let finalization_sha = Sha256Hex::parse(&self.finalization_sha)
            .map_err(|error| format!("Source finalization SHA-256 · {error}"))?;
        let processing = self.processing.parse().map_err(|_| {
            "Enter an original processing time as an integer in monotonic nanoseconds.".to_owned()
        })?;
        let ordinal = if self.ordinal.is_empty() {
            None
        } else {
            Some(
                self.ordinal
                    .parse()
                    .map_err(|_| "Enter the original zero-based journal ordinal.".to_owned())?,
            )
        };
        Ok(Query {
            result,
            result_sha,
            finalization_sha,
            processing,
            ordinal,
        })
    }
}

#[derive(Default)]
enum State {
    #[default]
    Idle,
    Reading(Pending),
    Refused(String),
    Ready(Cut),
}

type Reply = Result<Cut, String>;

struct Pending {
    reply: mpsc::Receiver<Reply>,
    cancel: Option<oneshot::Sender<()>>,
    worker: Option<JoinHandle<()>>,
}

impl Pending {
    fn start(ctx: egui::Context, query: Query) -> Result<Self, String> {
        let (send, reply) = mpsc::sync_channel(1);
        let (cancel, cancelled) = oneshot::channel();
        let worker = thread::Builder::new()
            .name("eew-sealed-event-inspection".to_owned())
            .spawn(move || {
                let result = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|error| error.to_string())
                    .and_then(|runtime| {
                        runtime.block_on(async {
                            tokio::select! {
                                _ = cancelled => Err("Journal inspection cancelled.".to_owned()),
                                reply = tokio::time::timeout(READ_DEADLINE, inspect(&query)) => {
                                    reply.map_err(|_| "Journal inspection timed out.".to_owned())?
                                }
                            }
                        })
                    });
                if send.send(result).is_ok() {
                    ctx.request_repaint();
                }
            })
            .map_err(|error| error.to_string())?;
        Ok(Self {
            reply,
            cancel: Some(cancel),
            worker: Some(worker),
        })
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        // Dropping the token cancels the worker and drops its kill-on-drop child.
        drop(self.cancel.take());
        if let Some(worker) = self.worker.take() {
            drop(worker.join());
        }
    }
}

async fn inspect(query: &Query) -> Reply {
    let daemon = std::env::current_exe()
        .map_err(|error| error.to_string())?
        .with_file_name(format!("eewd{}", std::env::consts::EXE_SUFFIX));
    inspect_with(&daemon, query).await
}

async fn inspect_with(daemon: &Path, query: &Query) -> Reply {
    let mut command = Command::new(daemon);
    command
        .arg("--inspect-regional-event-archive")
        .arg(&query.result)
        .arg(query.result_sha.to_hex())
        .arg(query.finalization_sha.to_hex())
        .arg(query.processing.to_string())
        .env("RUST_LOG", "error")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    if let Some(ordinal) = query.ordinal {
        command
            .arg("--regional-event-archive-ordinal")
            .arg(ordinal.to_string());
    }
    let mut child = command
        .spawn()
        .map_err(|error| format!("Could not start eewd beside the console executable. {error}"))?;
    let stdout = child.stdout.take().ok_or("Missing verifier output pipe.")?;
    let stderr = child.stderr.take().ok_or("Missing verifier error pipe.")?;
    let (stdout, stderr, status) = tokio::try_join!(
        read_bounded(stdout, MAX_REPLY_BYTES),
        read_bounded(stderr, MAX_ERROR_BYTES),
        async { child.wait().await.map_err(|error| error.to_string()) },
    )?;
    if !status.success() {
        return Err(refusal(&stdout, &stderr));
    }
    Cut::decode(query, &stdout)
}

async fn read_bounded(stream: impl AsyncRead + Unpin, limit: usize) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    stream
        .take(u64::try_from(limit + 1).map_err(|error| error.to_string())?)
        .read_to_end(&mut bytes)
        .await
        .map_err(|error| error.to_string())?;
    if bytes.len() > limit {
        return Err("The journal verifier exceeded its output limit.".to_owned());
    }
    Ok(bytes)
}

fn refusal(stdout: &[u8], stderr: &[u8]) -> String {
    // eewd's failed inspection explains itself in a structured tracing event.
    let stdout = String::from_utf8_lossy(stdout);
    let stderr = String::from_utf8_lossy(stderr);
    let detail = stdout.lines().chain(stderr.lines()).find_map(|line| {
        let log: Value = serde_json::from_str(line).ok()?;
        log["fields"]["error"].as_str().map(ToOwned::to_owned)
    });
    detail
        .or_else(|| {
            stderr
                .lines()
                .find(|line| !line.trim().is_empty())
                .map(ToOwned::to_owned)
        })
        .unwrap_or_else(|| "The journal verifier refused this cut.".to_owned())
}

impl Inspector {
    pub(super) fn open(&mut self) {
        self.open = true;
    }

    pub(super) fn window(&mut self, ctx: &egui::Context) {
        if !self.open {
            return;
        }
        if let State::Reading(pending) = &self.state {
            match pending.reply.try_recv() {
                Ok(Ok(cut)) => self.state = State::Ready(cut),
                Ok(Err(error)) => self.state = State::Refused(error),
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.state = State::Refused("The journal verifier stopped.".to_owned());
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        let mut open = self.open;
        egui::Window::new("Original regional event journal")
            .open(&mut open)
            .default_width(600.0)
            .max_height((ctx.content_rect().height() - 130.0).max(180.0))
            .vscroll(true)
            .show(ctx, |ui| {
                note(ui, "Read-only recorded history. Host UTC is unqualified.");
                let reading = matches!(self.state, State::Reading(_));
                ui.add_enabled_ui(!reading, |ui| {
                    input(ui, "Stopped result.json path", &mut self.draft.result, 4096);
                    input(ui, "Result SHA-256", &mut self.draft.result_sha, 64);
                    input(
                        ui,
                        "Source finalization SHA-256",
                        &mut self.draft.finalization_sha,
                        64,
                    );
                    input(
                        ui,
                        "Processing monotonic time in ns",
                        &mut self.draft.processing,
                        20,
                    );
                    input(
                        ui,
                        "Journal ordinal (optional)",
                        &mut self.draft.ordinal,
                        20,
                    );
                    if ui.button("Inspect recorded cut").clicked() {
                        self.state = match self
                            .draft
                            .query()
                            .and_then(|query| Pending::start(ctx.clone(), query))
                        {
                            Ok(pending) => State::Reading(pending),
                            Err(error) => State::Refused(error),
                        };
                    }
                });
                match &mut self.state {
                    State::Idle => {}
                    State::Reading(_) => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("Verifying the sealed journal…");
                        });
                    }
                    State::Refused(error) => {
                        ui.strong("Journal inspection refused");
                        ui.label(error.as_str());
                    }
                    State::Ready(cut) => show_cut(ui, cut),
                }
            });
        self.open = open;
        if !open && matches!(self.state, State::Reading(_)) {
            self.state = State::Idle;
        }
    }
}

fn input(ui: &mut Ui, name: &str, value: &mut String, limit: usize) {
    let label = ui.label(name);
    ui.add(
        egui::TextEdit::singleline(value)
            .char_limit(limit)
            .desired_width(f32::INFINITY),
    )
    .labelled_by(label.id);
}

struct Cut {
    result_sha: Sha256Hex,
    finalization_sha: Sha256Hex,
    ordinal: u64,
    disposition: String,
    processing: String,
    station_admission: Option<String>,
    withdrawal_trigger: Option<String>,
    products: Vec<Record>,
}

impl Cut {
    fn decode(query: &Query, bytes: &[u8]) -> Reply {
        let reply: Value = serde_json::from_slice(bytes)
            .map_err(|error| format!("Unreadable journal verifier output. {error}"))?;
        let ordinal = reply["journal_ordinal"]
            .as_u64()
            .ok_or("Missing original journal ordinal.")?;
        if reply["warning_capability"] != false
            || reply["regional_result_sha256"] != query.result_sha.to_hex()
            || reply["source_finalization_sha256"] != query.finalization_sha.to_hex()
            || query.ordinal.is_some_and(|requested| requested != ordinal)
        {
            return Err("Verifier output differs from the requested journal identity.".to_owned());
        }
        let cut = &reply["recorded_source_cut"];
        let disposition = match cut["record_type"].as_str() {
            Some("native_source_update") => "Source publication",
            Some("finalization") => "Source finalization",
            _ => return Err("Unsupported recorded source cut.".to_owned()),
        };
        if cut["warning_capability"] != false
            || cut["processing_clock"]["monotonic"].as_u64() != Some(query.processing)
        {
            return Err("Verifier output differs from the requested processing clock.".to_owned());
        }
        let processing = recorded_clock(&cut["processing_clock"])?;
        let station_admission = (!cut["station_admission_clock"].is_null())
            .then(|| recorded_clock(&cut["station_admission_clock"]))
            .transpose()?;
        let products: Vec<ProductEnvelope> =
            serde_json::from_value(cut["products"].clone()).map_err(|error| error.to_string())?;
        let mut products = products
            .into_iter()
            .map(Record::decode)
            .collect::<Result<Vec<_>, _>>()?;
        let sources = products
            .iter()
            .filter_map(Record::source_reference)
            .collect::<BTreeMap<_, _>>();
        for product in &mut products {
            product.bind_archived_arrival(&sources, query.processing);
        }
        Ok(Self {
            result_sha: query.result_sha,
            finalization_sha: query.finalization_sha,
            ordinal,
            disposition: disposition.to_owned(),
            processing,
            station_admission,
            withdrawal_trigger: cut["withdrawal_trigger"].as_str().map(ToOwned::to_owned),
            products,
        })
    }
}

fn recorded_clock(raw: &Value) -> Result<String, String> {
    let monotonic = raw["monotonic"]
        .as_u64()
        .ok_or("Missing recorded monotonic clock.")?;
    let utc = raw["utc"].as_i64().ok_or("Missing recorded host UTC.")?;
    let utc = UtcTimestamp::from_unix_nanos(utc).map_err(|error| error.to_string())?;
    Ok(format!(
        "{monotonic} ns · {}",
        ProtocolTimestamp::from_utc(utc)
    ))
}

struct Record {
    envelope: ProductEnvelope,
    detail: Detail,
}

enum Detail {
    Hypothesis,
    Source(Box<SourceRevisionV2>),
    Magnitude(Box<SourceMagnitudeObservation>),
    Arrival(Box<RecordedArrival>),
}

struct RecordedArrival {
    field: ArrivalField,
    timing: Option<LiveSourceTiming>,
    inspection: Option<ArchivedArrivalInspection>,
}

#[derive(Default)]
struct ArchivedArrivalInspection {
    held: Option<GeoPoint>,
}

impl ArchivedArrivalInspection {
    fn show(&mut self, ui: &mut Ui, field: &ArrivalField, epoch: UtcTimestamp) {
        ui.strong(match field.phase {
            Phase::P => "Archived P geographic inspection",
            Phase::S => "Archived S geographic inspection",
        });
        stacked_field(
            ui,
            "Original field epoch (unqualified UTC)",
            &ProtocolTimestamp::from_utc(epoch).to_string(),
        );
        let original = NativeField::Arrival(field);
        native_cell_picker(ui, original, &mut self.held);
        self.draw_grid(ui, field);
        if let Some(held) = &self.held {
            inspect_native_field(ui, original, Some(held), None, false, true);
        }
    }

    fn draw_grid(&mut self, ui: &mut Ui, field: &ArrivalField) {
        let grid = &field.grid;
        let (frame, response) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), 170.0),
            egui::Sense::click(),
        );
        let viewport = Rect::new(frame.left(), frame.top(), frame.width(), frame.height());
        let Ok(projection) =
            DisplayTransform::fit_grid(grid, viewport, ui.ctx().pixels_per_point())
        else {
            note(ui, "Geographic view unavailable for this grid.");
            return;
        };
        ui.ctx().accesskit_node_builder(response.id, |node| {
            node.set_label(format!("Archived {} geographic grid", field.phase.label()));
        });
        if response.clicked()
            && let Some(point) = response.interact_pointer_pos()
        {
            self.held = projection
                .cell_at(grid, Point::new(point.x, point.y))
                .and_then(|(row, column)| grid.cell_center(row, column).ok());
        }

        let bounds = projection.content();
        let rect = egui::Rect::from_min_size(
            egui::pos2(bounds.x, bounds.y),
            egui::vec2(bounds.width, bounds.height),
        );
        let painter = ui.painter_at(frame);
        let outline = egui::Stroke::new(1.0_f32, paint(neutral::HAIRLINE));
        painter.rect_filled(rect, 0.0, paint(neutral::SURFACE_1));
        painter.rect_stroke(rect, 0.0, outline, egui::StrokeKind::Inside);
        let (width, height) = projection.cell_size(grid);
        for step in [egui::vec2(width, 0.0), egui::vec2(0.0, height)] {
            let mut start = rect.min + step;
            let mut end = if step.x > 0.0 {
                egui::pos2(start.x, rect.bottom())
            } else {
                egui::pos2(rect.right(), start.y)
            };
            while step.length() >= 6.0
                && start.x < rect.right() - step.x / 2.0
                && start.y < rect.bottom() - step.y / 2.0
            {
                painter.line_segment([start, end], outline);
                start += step;
                end += step;
            }
        }
        if let Some(held) = &self.held {
            let centre = projection.project_point(held);
            let cell = egui::Rect::from_center_size(
                egui::pos2(centre.x, centre.y),
                egui::vec2(width, height),
            );
            painter.rect_stroke(
                cell,
                0.0,
                egui::Stroke::new(2.0_f32, paint(neutral::TEXT_PRIMARY)),
                egui::StrokeKind::Inside,
            );
        }
    }
}

impl Record {
    fn decode(mut envelope: ProductEnvelope) -> Result<Self, String> {
        envelope.validate().map_err(|error| error.to_string())?;
        let payload = envelope.payload.take();
        let malformed = |error: serde_json::Error| error.to_string();
        let detail = match (
            envelope.product_kind,
            envelope.payload_schema_version.as_str(),
        ) {
            (ProductKind::EventHypothesis, _) => Detail::Hypothesis,
            (ProductKind::SourceRevision, SourceRevisionV2::LIVE_SCHEMA) => Detail::Source(
                Box::new(serde_json::from_value(payload).map_err(malformed)?),
            ),
            (ProductKind::SourceRevision, SOURCE_MAGNITUDE_SCHEMA) => Detail::Magnitude(Box::new(
                serde_json::from_value(payload).map_err(malformed)?,
            )),
            (ProductKind::ArrivalField, ArrivalField::SCHEMA) => {
                let timing = payload
                    .get("live_timing")
                    .and_then(|timing| serde_json::from_value(timing.clone()).ok());
                Detail::Arrival(Box::new(RecordedArrival {
                    field: serde_json::from_value(payload).map_err(malformed)?,
                    timing,
                    inspection: None,
                }))
            }
            _ => return Err("Unsupported original event product schema.".to_owned()),
        };
        Ok(Self { envelope, detail })
    }

    fn source_reference(&self) -> Option<(String, LiveSourceTiming)> {
        let Detail::Source(source) = &self.detail else {
            return None;
        };
        let timing = source.live_timing.as_ref()?;
        (self.envelope.lifecycle.is_current()
            && source.lifecycle.may_drive_display()
            && source.product_id == self.envelope.product_id.as_str()
            && u64::from(source.revision) == self.envelope.revision.get()
            && source.validate().is_ok())
        .then(|| {
            (
                format!("{}:{}", source.product_id, source.revision),
                timing.clone(),
            )
        })
    }

    fn bind_archived_arrival(
        &mut self,
        sources: &BTreeMap<String, LiveSourceTiming>,
        processing: u64,
    ) {
        let Detail::Arrival(arrival) = &mut self.detail else {
            return;
        };
        let field = &arrival.field;
        let bound = arrival.timing.as_ref().is_some_and(|timing| {
            sources.get(&field.source_revision_id) == Some(timing)
                && timing.published_monotonic.nanos() <= processing
                && processing < timing.expiry_monotonic.nanos()
        });
        let eligible = self.envelope.lifecycle.is_current()
            && field.schema_version == ArrivalField::SCHEMA
            && field.product_id == self.envelope.product_id.as_str()
            && field.validate().is_ok()
            && bound
            && self.envelope.lineage.iter().any(|reference| {
                reference.kind == LineageKind::Product
                    && reference.id.as_str() == field.source_revision_id
            });
        arrival.inspection = eligible.then(ArchivedArrivalInspection::default);
    }

    fn show(&mut self, ui: &mut Ui) {
        let label = match &self.detail {
            Detail::Hypothesis => Cow::Borrowed("Event hypothesis"),
            Detail::Source(_) => Cow::Borrowed("Source"),
            Detail::Magnitude(magnitude) => Cow::Owned(format!(
                "Local magnitude · {}",
                magnitude_label(&magnitude.estimate)
            )),
            Detail::Arrival(arrival) => match arrival.field.phase {
                Phase::P => Cow::Borrowed("P arrival field"),
                Phase::S => Cow::Borrowed("S arrival field"),
            },
        };
        let envelope = &self.envelope;
        egui::CollapsingHeader::new(format!(
            "{label} · revision {} · recorded {:?}",
            envelope.revision, envelope.lifecycle
        ))
        .id_salt(envelope.product_id.as_str())
        .show(ui, |ui| {
            stacked_field(ui, "Original product", envelope.product_id.as_str());
            field(
                ui,
                "Effective host UTC",
                &envelope.effective_utc.to_string(),
            );
            if let Some(reason) = &envelope.status_reason {
                stacked_field(ui, "Original disposition", reason);
            }
            match &mut self.detail {
                Detail::Hypothesis => {}
                Detail::Source(source) => SourceDetails::from(source.as_ref()).show(ui),
                Detail::Magnitude(magnitude) => {
                    field(ui, "Magnitude", &magnitude_label(&magnitude.estimate));
                    stacked_field(ui, "Source product", &magnitude.source_product_id);
                    field(
                        ui,
                        "Source revision",
                        &magnitude.source_revision.to_string(),
                    );
                    if let Some(reason) = &magnitude.unavailable_reason {
                        field(ui, "Magnitude unavailable reason", reason);
                    }
                }
                Detail::Arrival(arrival) => {
                    stacked_field(
                        ui,
                        "Original source revision",
                        &arrival.field.source_revision_id,
                    );
                    field(ui, "Grid", &arrival.field.grid.grid_id);
                    field(ui, "Velocity model", &arrival.field.velocity_model_id);
                    if let (Some(inspection), Some(timing)) =
                        (&mut arrival.inspection, &arrival.timing)
                    {
                        inspection.show(ui, &arrival.field, timing.session_start_utc);
                    } else if envelope.lifecycle.is_current() {
                        note(
                            ui,
                            "Archived geographic inspection unavailable for this cut.",
                        );
                    }
                }
            }
        });
    }
}

fn show_cut(ui: &mut Ui, cut: &mut Cut) {
    ui.separator();
    ui.heading(format!(
        "{} · journal ordinal {}",
        cut.disposition, cut.ordinal
    ));
    field(ui, "Recorded processing", &cut.processing);
    field(
        ui,
        "Recorded station admission",
        cut.station_admission.as_deref().unwrap_or("Unavailable"),
    );
    if let Some(trigger) = &cut.withdrawal_trigger {
        field(ui, "Original withdrawal trigger", trigger);
    }
    if cut.products.is_empty() {
        note(ui, "This recorded cut contains no product envelopes.");
    }
    ui.push_id((cut.result_sha, cut.finalization_sha, cut.ordinal), |ui| {
        for product in &mut cut.products {
            product.show(ui);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn query() -> Query {
        Query {
            result: PathBuf::from("authored/result.json"),
            result_sha: Sha256Hex::from_content_hash(eew_domain::ContentHash::from_bytes([1; 32])),
            finalization_sha: Sha256Hex::from_content_hash(eew_domain::ContentHash::from_bytes(
                [2; 32],
            )),
            processing: 6_500_000_000,
            ordinal: Some(16),
        }
    }

    #[test]
    fn verifier_reply_keeps_the_original_clock_and_requires_the_requested_identity()
    -> Result<(), String> {
        let query = query();
        let mut reply = json!({
            "regional_result_sha256": query.result_sha,
            "source_finalization_sha256": query.finalization_sha,
            "journal_ordinal": 16,
            "warning_capability": false,
            "recorded_source_cut": {
                "record_type": "native_source_update",
                "processing_clock": {"monotonic": query.processing, "utc": 1_484_006_431_500_000_000_i64},
                "station_admission_clock": null,
                "withdrawal_trigger": "selected_station_generation_changed",
                "warning_capability": false,
                "products": [],
            },
        });
        let decode = |value: &Value| Cut::decode(&query, value.to_string().as_bytes());
        let cut = decode(&reply)?;
        assert_eq!(cut.processing, "6500000000 ns · 2017-01-10T00:00:31.5Z");
        assert!(cut.station_admission.is_none());
        assert_eq!(
            cut.withdrawal_trigger.as_deref(),
            Some("selected_station_generation_changed")
        );
        reply["journal_ordinal"] = json!(17);
        assert!(decode(&reply).is_err());
        reply["journal_ordinal"] = json!(16);
        reply["recorded_source_cut"]["processing_clock"]["monotonic"] = json!(query.processing - 1);
        assert!(decode(&reply).is_err());
        reply["recorded_source_cut"]["processing_clock"]["monotonic"] = json!(query.processing);
        reply["source_finalization_sha256"] = json!(query.result_sha);
        assert!(decode(&reply).is_err());
        Ok(())
    }

    #[tokio::test]
    async fn verifier_pipe_refuses_oversize_reply_and_preserves_structured_refusal() {
        assert_eq!(
            read_bounded(&b"abc"[..], 3).await.as_deref(),
            Ok(b"abc".as_slice())
        );
        assert!(read_bounded(&b"abcd"[..], 3).await.is_err());
        let message = br#"{"fields":{"error":"regional journal terminal SHA-256 mismatch"}}"#;
        assert_eq!(
            refusal(message, b""),
            "regional journal terminal SHA-256 mismatch"
        );
    }

    #[tokio::test]
    #[ignore = "requires the retained sealed run, native inspector receipt and local eewd binary"]
    async fn sealed_archive_p_geography_uses_the_exact_recorded_cut()
    -> Result<(), Box<dyn std::error::Error>> {
        verify_sealed_arrival_geography(Phase::P).await
    }

    #[tokio::test]
    #[ignore = "requires the retained sealed run, native inspector receipt and local eewd binary"]
    async fn sealed_archive_s_geography_uses_the_exact_recorded_cut()
    -> Result<(), Box<dyn std::error::Error>> {
        verify_sealed_arrival_geography(Phase::S).await
    }

    async fn verify_sealed_arrival_geography(
        phase: Phase,
    ) -> Result<(), Box<dyn std::error::Error>> {
        use sha2::{Digest, Sha256};

        let run = PathBuf::from(std::env::var_os("EEW_SEALED_ARCHIVE_P_RUN").ok_or("sealed run")?);
        let receipt = std::env::var_os("EEW_SEALED_ARCHIVE_P_RECEIPT").ok_or("native receipt")?;
        let daemon =
            PathBuf::from(std::env::var_os("EEW_SEALED_ARCHIVE_P_EEWD").ok_or("eewd binary")?);
        let receipt: Value = serde_json::from_slice(&std::fs::read(receipt)?)?;
        let pinned = &receipt["original_files"];
        let segment = "regional-source.journal/segment-00000000.jsonl";
        let bytes = std::fs::read(run.join(segment))?;
        assert_eq!(pinned[segment], format!("{:x}", Sha256::digest(&bytes)));
        let query_for = |disposition: &str| -> Result<Query, Box<dyn std::error::Error>> {
            let observed = &receipt["observations"][disposition];
            Ok(Query {
                result: run.join("result.json"),
                result_sha: Sha256Hex::parse(pinned["result.json"].as_str().ok_or("result pin")?)?,
                finalization_sha: Sha256Hex::parse(
                    pinned["regional-source.journal/finalization.jsonl"]
                        .as_str()
                        .ok_or("source seal pin")?,
                )?,
                processing: observed["processing_ns"]
                    .as_u64()
                    .ok_or("processing clock")?,
                ordinal: Some(observed["ordinal"].as_u64().ok_or("journal ordinal")?),
            })
        };

        let active = query_for("active")?;
        let raw: Value = serde_json::from_slice(
            bytes
                .split(|byte| *byte == b'\n')
                .nth(usize::try_from(active.ordinal.ok_or("active ordinal")?)?)
                .ok_or("original row")?,
        )?;
        let original = raw["products"]
            .as_array()
            .and_then(|products| {
                products
                    .iter()
                    .find(|p| p["payload"]["phase"] == phase.label())
            })
            .ok_or("original phase envelope")?;
        let mut cut = tokio::time::timeout(READ_DEADLINE, inspect_with(&daemon, &active)).await??;
        assert_eq!(cut.ordinal, active.ordinal.ok_or("selected ordinal")?);
        let sources = cut
            .products
            .iter()
            .filter_map(Record::source_reference)
            .collect::<BTreeMap<_, _>>();
        let record = cut
            .products
            .iter_mut()
            .find(|record| {
                original["product_id"].as_str() == Some(record.envelope.product_id.as_str())
            })
            .ok_or("bound original phase envelope")?;
        assert_eq!(
            original["revision"].as_u64(),
            Some(record.envelope.revision.get())
        );
        let Detail::Arrival(arrival) = &mut record.detail else {
            return Err("expected original phase arrival".into());
        };
        let raw_body = &original["payload"];
        assert_eq!(arrival.field.phase, phase);
        assert_eq!(serde_json::to_value(&arrival.field.grid)?, raw_body["grid"]);
        let inspection = arrival
            .inspection
            .as_mut()
            .ok_or("phase geography admission")?;
        inspection.held = Some(arrival.field.grid.cell_center(0, 0)?);
        let original_epoch = UtcTimestamp::from_unix_nanos(
            raw_body["live_timing"]["session_start_utc"]
                .as_i64()
                .ok_or("original field epoch UTC")?,
        )?;
        let timing = arrival.timing.as_ref().ok_or("admitted arrival timing")?;
        assert_eq!(timing.session_start_utc, original_epoch);
        assert_ne!(original_epoch, record.envelope.effective_utc.utc());
        let rendered = crate::a11y::tree_of(|ui| {
            inspection.show(ui, &arrival.field, timing.session_start_utc);
        });
        let text = rendered
            .nodes
            .iter()
            .flat_map(|(_, node)| node.label().into_iter().chain(node.value()))
            .collect::<Vec<_>>()
            .join(" ");
        let cell = |surface: &str| raw_body[surface][0].as_f64().ok_or("original cell value");
        let expected = format!(
            "{:.6} / {:.6} / {:.6} s; original field epoch",
            cell("earliest_s")?,
            cell("nominal_s")?,
            cell("latest_s")?
        );
        let grid_label = format!("Archived {} geographic grid", phase.label());
        let reference_only = format!("{} conditional reference; no countdown", phase.label());
        let epoch = ProtocolTimestamp::from_utc(original_epoch).to_string();
        for value in [
            grid_label.as_str(),
            "Original field epoch (unqualified UTC)",
            epoch.as_str(),
            "r000c000 · index 0 · held",
            raw_body["source_revision_id"]
                .as_str()
                .ok_or("original source reference")?,
            expected.as_str(),
            reference_only.as_str(),
        ] {
            assert!(text.contains(value), "{value}: {text}");
        }
        record.envelope.lineage.clear();
        record.bind_archived_arrival(&sources, active.processing);
        assert!(matches!(&record.detail, Detail::Arrival(arrival) if arrival.inspection.is_none()));
        let other = cut
            .products
            .iter()
            .find_map(|record| match &record.detail {
                Detail::Arrival(arrival) if arrival.field.phase != phase => Some(arrival),
                _ => None,
            })
            .ok_or("other original phase")?;
        assert_ne!(
            other.field.nominal_s[0].to_bits(),
            cell("nominal_s")?.to_bits()
        );
        assert!(
            other
                .inspection
                .as_ref()
                .is_some_and(|inspection| inspection.held.is_none())
        );

        let mut ambiguous = query_for("active")?;
        ambiguous.ordinal = None;
        assert!(
            tokio::time::timeout(READ_DEADLINE, inspect_with(&daemon, &ambiguous))
                .await?
                .is_err()
        );
        let cancelled = query_for("cancelled")?;
        let cut = tokio::time::timeout(READ_DEADLINE, inspect_with(&daemon, &cancelled)).await??;
        let record = cut
            .products
            .iter()
            .find(|record| {
                original["product_id"].as_str() == Some(record.envelope.product_id.as_str())
            })
            .ok_or("original cancelled phase envelope")?;
        assert_eq!(
            record.envelope.lifecycle,
            eew_protocol::Lifecycle::Cancelled
        );
        assert!(matches!(&record.detail, Detail::Arrival(arrival) if arrival.inspection.is_none()));
        Ok(())
    }
}
