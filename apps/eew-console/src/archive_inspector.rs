//! Read-only journal inspection via the sibling daemon's existing verifier.

use std::{
    borrow::Cow,
    path::PathBuf,
    process::Stdio,
    sync::mpsc,
    thread::{self, JoinHandle},
    time::Duration,
};

use eew_domain::UtcTimestamp;
use eew_products::{
    arrival::ArrivalField,
    local_magnitude::{SOURCE_MAGNITUDE_SCHEMA, SourceMagnitudeObservation},
    source_v2::SourceRevisionV2,
};
use eew_protocol::{ProductEnvelope, ProductKind, ProtocolTimestamp, Sha256Hex};
use egui::Ui;
use serde_json::Value;
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
    sync::oneshot,
};

use crate::{
    event_view::{SourceDetails, magnitude_label},
    theme::{field, note, stacked_field},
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
                match &self.state {
                    State::Idle => {}
                    State::Reading(_) => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("Verifying the sealed journal…");
                        });
                    }
                    State::Refused(error) => {
                        ui.strong("Journal inspection refused");
                        ui.label(error);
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
        let products = products
            .into_iter()
            .map(Record::decode)
            .collect::<Result<_, _>>()?;
        Ok(Self {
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
    Arrival(Box<ArrivalField>),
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
            (ProductKind::ArrivalField, ArrivalField::SCHEMA) => Detail::Arrival(Box::new(
                serde_json::from_value(payload).map_err(malformed)?,
            )),
            _ => return Err("Unsupported original event product schema.".to_owned()),
        };
        Ok(Self { envelope, detail })
    }

    fn show(&self, ui: &mut Ui) {
        let label = match &self.detail {
            Detail::Hypothesis => Cow::Borrowed("Event hypothesis"),
            Detail::Source(_) => Cow::Borrowed("Source"),
            Detail::Magnitude(magnitude) => Cow::Owned(format!(
                "Local magnitude · {}",
                magnitude_label(&magnitude.estimate)
            )),
            Detail::Arrival(arrival) => match arrival.phase {
                eew_products::arrival::Phase::P => Cow::Borrowed("P arrival field"),
                eew_products::arrival::Phase::S => Cow::Borrowed("S arrival field"),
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
            match &self.detail {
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
                    stacked_field(ui, "Original source revision", &arrival.source_revision_id);
                    field(ui, "Grid", &arrival.grid.grid_id);
                    field(ui, "Velocity model", &arrival.velocity_model_id);
                }
            }
        });
    }
}

fn show_cut(ui: &mut Ui, cut: &Cut) {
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
    for product in &cut.products {
        product.show(ui);
    }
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
}
