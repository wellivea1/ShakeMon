//! Opt-in sound for the selected site's current experimental in-window alert.
use std::{
    collections::VecDeque,
    io::{self, Cursor},
    path::PathBuf,
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};

use eew_core::LifecycleDecisionId;
use rodio::{OutputStreamBuilder, Sink, buffer::SamplesBuffer};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Cue {
    #[default]
    Off,
    /// Saved as "chime" before its rename; a saved "two_note", now removed,
    /// plays this instead of failing to load.
    #[serde(rename = "chime", alias = "two_note")]
    Electro,
    Tap,
    Blip,
    Triad,
    Rise,
    Pulse,
}

impl Cue {
    /// Every cue in the order setup lists them: off, short, then long.
    pub(crate) const ALL: [Self; 7] = [
        Self::Off,
        Self::Tap,
        Self::Blip,
        Self::Electro,
        Self::Triad,
        Self::Rise,
        Self::Pulse,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Electro => "Electro",
            Self::Tap => "Tap",
            Self::Blip => "Blip",
            Self::Triad => "Triad",
            Self::Rise => "Rise",
            Self::Pulse => "Pulse",
        }
    }
    fn samples(self) -> Option<SamplesBuffer> {
        let bytes: &[u8] = match self {
            Self::Off => return None,
            Self::Electro => include_bytes!("../../../assets/alert-sounds/electro.wav"),
            Self::Tap => include_bytes!("../../../assets/alert-sounds/tap.wav"),
            Self::Blip => include_bytes!("../../../assets/alert-sounds/blip.wav"),
            Self::Triad => include_bytes!("../../../assets/alert-sounds/triad.wav"),
            Self::Rise => include_bytes!("../../../assets/alert-sounds/rise.wav"),
            Self::Pulse => include_bytes!("../../../assets/alert-sounds/pulse.wav"),
        };
        let mut file = hound::WavReader::new(Cursor::new(bytes)).ok()?;
        let spec = file.spec();
        let pcm = file
            .samples::<i16>()
            .map(|s| s.map(|v| f32::from(v) / 32768.0))
            .collect::<Result<Vec<_>, _>>()
            .ok()?;
        Some(SamplesBuffer::new(spec.channels, spec.sample_rate, pcm))
    }
}

#[derive(Default)]
struct Router {
    current: Option<LifecycleDecisionId>,
    heard: VecDeque<LifecycleDecisionId>,
}

impl Router {
    fn update(&mut self, id: Option<LifecycleDecisionId>) -> Option<bool> {
        if self.current == id {
            return None;
        }
        self.current = id;
        let Some(id) = id else {
            return Some(false);
        };
        if self.heard.contains(&id) {
            return Some(false);
        }
        if self.heard.len() >= 64 {
            self.heard.pop_front();
        }
        self.heard.push_back(id);
        Some(true)
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Play {
    cue: Cue,
    until: Instant,
}

#[derive(Default)]
struct OutputState {
    desired: Option<Play>,
    problem: Option<&'static str>,
}

/// The device is opened on demand off the UI thread. A single pending wake is
/// sufficient: the worker reads the latest request again after opening a device.
struct Output {
    state: Arc<Mutex<OutputState>>,
    wake: mpsc::SyncSender<()>,
}
impl Output {
    fn start(ctx: egui::Context) -> io::Result<Self> {
        let state = Arc::new(Mutex::new(OutputState::default()));
        let (wake, events) = mpsc::sync_channel(1);
        let worker = state.clone();
        std::thread::Builder::new().name("ShakeMon alert sound".into()).spawn(move || {
            let read = || worker.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut pending = false;
            loop {
                if !pending && events.recv().is_err() { break; }
                pending = false;
                let Some(play) = read().desired else { continue; };
                if Instant::now() >= play.until { continue; }
                let output = OutputStreamBuilder::open_default_stream();
                let mut state = read();
                if state.desired != Some(play) || Instant::now() >= play.until { continue; }
                let Ok(mut stream) = output else {
                    state.problem = Some("Audio output unavailable. Check the system output device and test again.");
                    ctx.request_repaint();
                    continue;
                };
                stream.log_on_drop(false);
                let Some(samples) = play.cue.samples() else { continue; };
                use rodio::Source;
                let duration = samples.total_duration().unwrap_or(Duration::from_secs(1));
                let sink = Sink::connect_new(stream.mixer());
                sink.append(samples);
                state.problem = None;
                drop(state);
                ctx.request_repaint();
                // Wake immediately on cancellation or replacement; allow one output
                // buffer to drain on natural completion, within the decision lease.
                let remaining = play.until.saturating_duration_since(Instant::now());
                match events.recv_timeout((duration + Duration::from_millis(100)).min(remaining)) {
                    Ok(()) => pending = true,
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        })?;
        Ok(Self { state, wake })
    }
    fn send(&self, play: Option<Play>) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .desired = play;
        let _already_awake = self.wake.try_send(());
    }
}

pub(crate) struct Sound {
    path: Option<PathBuf>,
    pub(crate) cue: Cue,
    router: Router,
    output: Option<Output>,
    preference_error: Option<&'static str>,
}

impl Sound {
    pub(crate) fn load(path: Option<PathBuf>) -> Self {
        let (cue, preference_error) = match path.as_deref().map(crate::setup::load_preference) {
            Some(Ok(cue)) => (cue, None),
            Some(Err(e)) if e.kind() != io::ErrorKind::NotFound => {
                (Cue::Off, Some("Could not read the saved alert sound."))
            }
            _ => (Cue::Off, None),
        };
        Self {
            path,
            cue,
            router: Router::default(),
            output: None,
            preference_error,
        }
    }
    pub(crate) fn problem(&self) -> Option<&'static str> {
        self.preference_error
            .or_else(|| self.output.as_ref()?.state.lock().ok()?.problem)
    }
    pub(crate) fn select(&mut self, cue: Cue) {
        self.stop();
        self.cue = cue;
        self.preference_error = self
            .path
            .as_deref()
            .and_then(|p| crate::setup::save_preference(p, &cue).err())
            .map(|_| "Could not save the alert sound. This choice applies to this session.");
    }
    pub(crate) fn observe(
        &mut self,
        id: Option<(LifecycleDecisionId, Instant)>,
        ctx: &egui::Context,
    ) {
        match self.router.update(id.map(|v| v.0)) {
            Some(true) if self.cue != Cue::Off => {
                if let Some((_, until)) = id {
                    self.play(until, ctx);
                }
            }
            Some(false) => self.stop(),
            _ => {}
        }
    }
    pub(crate) fn preview(&mut self, ctx: &egui::Context) {
        self.play(Instant::now() + Duration::from_secs(3), ctx);
    }
    fn play(&mut self, until: Instant, ctx: &egui::Context) {
        if self.cue == Cue::Off || until <= Instant::now() {
            return;
        }
        if self.output.is_none() {
            match Output::start(ctx.clone()) {
                Ok(output) => self.output = Some(output),
                Err(_) => {
                    self.preference_error = Some("Could not start audio playback.");
                    return;
                }
            }
        }
        if let Some(output) = &self.output {
            output.send(Some(Play {
                cue: self.cue,
                until,
            }));
        }
    }
    fn stop(&self) {
        if let Some(output) = &self.output {
            output.send(None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rodio::Source;

    #[test]
    fn bundled_cues_are_audible_mono_and_span_short_to_long()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut durations = Vec::new();
        for cue in Cue::ALL.into_iter().filter(|cue| *cue != Cue::Off) {
            let source = cue.samples().ok_or("missing waveform")?;
            assert_eq!(source.channels(), 1);
            assert_eq!(source.sample_rate(), 44_100);
            let duration = source.total_duration().ok_or("duration")?;
            assert!(
                (Duration::from_millis(200)..Duration::from_secs(4)).contains(&duration),
                "{cue:?} lasts {duration:?}"
            );
            let peak = source.fold(0_f32, |p, s| p.max(s.abs()));
            assert!((0.70..0.74).contains(&peak), "{cue:?} peaks at {peak}");
            durations.push(duration);
        }
        // Shorter and longer choices than the original half-second chime.
        assert!(durations.iter().any(|d| *d < Duration::from_millis(400)));
        assert!(durations.iter().any(|d| *d > Duration::from_secs(1)));
        assert!(durations.iter().any(|d| *d > Duration::from_secs(3)));
        Ok(())
    }

    #[test]
    fn saved_sounds_survive_restart_and_the_rename() -> Result<(), Box<dyn std::error::Error>> {
        let home = tempfile::tempdir()?;
        let path = Some(home.path().join("alert-sound.json"));
        let mut sound = Sound::load(path.clone());
        assert_eq!(sound.cue, Cue::Off);
        sound.select(Cue::Pulse);
        assert_eq!(Sound::load(path.clone()).cue, Cue::Pulse);
        // Earlier builds saved "chime" and "two_note".
        for saved in ["\"chime\"", "\"two_note\""] {
            std::fs::write(path.as_ref().ok_or("path")?, saved)?;
            assert_eq!(Sound::load(path.clone()).cue, Cue::Electro);
        }
        sound.select(Cue::Electro);
        assert_eq!(
            std::fs::read_to_string(path.as_ref().ok_or("path")?)?.trim(),
            "\"chime\""
        );
        Ok(())
    }

    #[test]
    fn revisions_reconnect_and_withdrawal_do_not_repeat_a_decision() {
        let mut r = Router::default();
        let id = LifecycleDecisionId {
            authority_sha256: eew_domain::ContentHash::from_bytes([3; 32]),
            sequence: 1,
        };
        assert_eq!(r.update(None), None);
        assert_eq!(r.update(Some(id)), Some(true));
        assert_eq!(r.update(Some(id)), None);
        assert_eq!(r.update(None), Some(false));
        assert_eq!(r.update(Some(id)), Some(false));
        assert_eq!(
            r.update(Some(LifecycleDecisionId { sequence: 2, ..id })),
            Some(true)
        );
    }
}
