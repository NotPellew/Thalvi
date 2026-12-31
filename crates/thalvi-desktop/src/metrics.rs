//! Opt-in local metrics and the recordings of each dictation, written off the capture path.

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use jiff::ZonedDateTime;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::private;
use crate::report::UserError;

mod dictation;

use dictation::Names;
pub(crate) use dictation::delete_recording;
pub use dictation::{Dictation, NotADictation};

/// How many events may wait for the writer before new ones are dropped.
pub const QUEUE_CAPACITY: usize = 256;

/// The size at which `metrics.jsonl` rotates; with two backups it holds at most 15 MiB.
const LOG_LIMIT: u64 = 5 * 1024 * 1024;

/// Held to append to `metrics.jsonl` or rotate it, since one process has several recorders.
static METRICS_LOG: Mutex<()> = Mutex::new(());

pub(crate) const RECORDING_RATE: u32 = 16_000;

/// Which kinds of data are recorded; all are off by default because they are personal data.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct RecordKinds {
    /// Timing and outcome events.
    pub metrics: bool,
    /// What was heard and how each dictation ended, as `text.txt` in the dictation's folder.
    pub text: bool,
    /// Microphone audio of each dictation: `speech.wav` after the wake cue, and `wake.wav` with
    /// about 2 s before the wake.
    pub audio: bool,
}

/// A metrics event. Model and endpoint calls report their real latency; the rest describe what
/// the user perceives and are never merged with them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    WakeLoad,
    /// Every minute of wake listening: how long scoring a frame took, and how long the microphone
    /// heard sound or quiet.
    WakeInference,
    /// A wake head's score rose near its threshold and fell back without crossing it.
    WakeNearMiss,
    /// A head crossed its threshold but the last 1.28 s peaked below the wake level floor.
    WakeRefused,
    /// A wake that led to no delivery: the dictation's folder and why.
    WakeNothing,
    WakeReset,
    TranscriptionReady,
    /// From the first speech the microphone heard in a capture to the recognizer's first words.
    PartialLag,
    /// From the last speech heard before a final result to that result.
    FinalLag,
    LiveStt,
    LiveSttFirstText,
    LiveSttDelta,
    /// One call to the writing model: time to the first text and in all, and how it ended.
    Writing,
    /// One dictation cleanup: the chat call's own latency and outcome, and separately how long
    /// the user waited from the dictation final until the paste.
    Cleanup,
    /// A delivered text with its number words as digits: how many numbers were rewritten, never
    /// the text.
    Numbers,
    /// Fetching and loading the local speech model.
    SpeechLoad,
    /// A model was unloaded to free memory: the memory held by its process before and after.
    ModelUnload,
    /// How long a dictation waited for a speech model that had been unloaded to free memory. The load's and the
    /// model's own latency stay in their own events.
    ReloadWait,
    /// Downloading a catalog speech model from the settings window.
    SpeechDownload,
    /// Installing the local chat model and prebuilt runtime.
    ChatDownload,
    /// Starting the local chat runtime, excluding generation.
    ChatLoad,
    /// Asking the server about its word list (`check`) or saving the list there (`share`).
    WordList,
    /// One local recognition: its engine, device, model latency and outcome.
    LocalStt,
    /// A whole-clip recognizer call skipped or a result dropped, and the rule that did it. Never text.
    RecognitionSkipped,
    ReadyCue,
    Cue,
    EndingState,
    EndingPause,
    EndCue,
    CaptureFlow,
    /// The dictation key went down: it started a capture, or was refused and why.
    HoldStart,
    /// The dictation key's capture ended; the duration is how long the key was down, or until
    /// the capture ended when a spoken ending came first.
    HoldEnd,
    /// From a hold's release to the words it pasted, when the recognizer was still behind at the
    /// release: `caught_up` when its final came, `bound` when 15 s ran out, `empty` when there
    /// was nothing to paste then. The model's own latency stays in its own event.
    ReleaseWait,
    /// From an interrupting microphone failure to the words it kept: `final` or `ended` when the
    /// recognizer answered, `cancelled`, `bound` when the wait ran out, `error` when it stopped.
    /// The model's own latency stays in its own event.
    InterruptedWait,
    /// One call to the desktop host; fields hold only the call's name.
    HostCall,
    /// What a paste's clipboard restore did: `restored` with its formats and bytes, `newer` when
    /// something was copied since, `kept` with why the old clipboard could not be copied, or
    /// `nothing`; the duration is how long reading the old clipboard took.
    ClipboardRestore,
    /// Microphone audio was lost: `xrun` for a discontinuity the system reported, `queue_full`
    /// when the engine stopped reading for ten seconds.
    AudioGap,
    /// One attempt to open a microphone: `ok` or the failure's code, how long it took, whether the
    /// default or a chosen device, and on failure the step and the backend's error. Never a name.
    MicrophoneOpen,
    /// One step of keeping the app updated: `check` and `download` carry the real latency of the
    /// update server; `install` is how long the restart into the new version took. Fields hold only
    /// the step, the channel and versions.
    Update,
    /// One overlay show: from the status that asked for it to the first frame attached, or to the
    /// failure when the surface never appeared. `ok` or that failure.
    OverlayShown,
    /// One watch of a field after a paste: why it ended, reads, suggestions and duration. Never text.
    FieldWatch,
}

impl Event {
    pub fn name(self) -> &'static str {
        match self {
            Self::WakeLoad => "desktop_wake_load",
            Self::WakeInference => "desktop_wake_inference",
            Self::WakeNearMiss => "desktop_wake_near_miss",
            Self::WakeRefused => "desktop_wake_refused",
            Self::WakeNothing => "desktop_wake_nothing",
            Self::WakeReset => "desktop_wake_reset",
            Self::TranscriptionReady => "desktop_transcription_ready",
            Self::PartialLag => "desktop_partial_lag",
            Self::FinalLag => "desktop_final_lag",
            Self::LiveStt => "desktop_live_stt",
            Self::LiveSttFirstText => "desktop_live_stt_first_text",
            Self::LiveSttDelta => "desktop_live_stt_delta",
            Self::Writing => "desktop_writing",
            Self::Cleanup => "desktop_cleanup",
            Self::Numbers => "desktop_numbers",
            Self::SpeechLoad => "desktop_speech_load",
            Self::ModelUnload => "desktop_model_unload",
            Self::ReloadWait => "desktop_reload_wait",
            Self::SpeechDownload => "desktop_speech_download",
            Self::ChatDownload => "desktop_chat_download",
            Self::ChatLoad => "desktop_chat_load",
            Self::WordList => "desktop_word_list",
            Self::LocalStt => "desktop_local_stt",
            Self::RecognitionSkipped => "desktop_recognition_skipped",
            Self::ReadyCue => "desktop_ready_cue",
            Self::Cue => "desktop_cue",
            Self::EndingState => "desktop_ending_state",
            Self::EndingPause => "desktop_ending_pause",
            Self::EndCue => "desktop_end_cue",
            Self::CaptureFlow => "desktop_capture_flow",
            Self::HoldStart => "desktop_hold_start",
            Self::HoldEnd => "desktop_hold_end",
            Self::ReleaseWait => "desktop_release_wait",
            Self::InterruptedWait => "desktop_interrupted_wait",
            Self::HostCall => "desktop_host_call",
            Self::ClipboardRestore => "desktop_clipboard_restore",
            Self::AudioGap => "desktop_audio_gap",
            Self::MicrophoneOpen => "desktop_microphone_open",
            Self::Update => "desktop_update",
            Self::OverlayShown => "desktop_overlay_shown",
            Self::FieldWatch => "desktop_field_watch",
        }
    }
}

/// Why recording could not start.
#[derive(Debug, thiserror::Error)]
pub enum RecorderError {
    #[error("This system has no per-user data directory to record into.")]
    NoDataDir,
    #[error("The recording writer could not start: {0}")]
    Writer(#[source] io::Error),
}

impl UserError for RecorderError {
    fn headline(&self) -> String {
        match self {
            Self::NoDataDir => "No folder to record into",
            Self::Writer(_) => "Recording can't start",
        }
        .to_owned()
    }
}

enum Message {
    Metric(String),
    Text {
        dictation: Dictation,
        line: String,
    },
    Audio {
        dictation: Dictation,
        name: &'static str,
        pcm: Vec<i16>,
    },
    Shutdown,
}

/// The kinds that are on, shared by a recorder and its handles so a change reaches them all.
#[derive(Default)]
struct LiveKinds {
    metrics: AtomicBool,
    text: AtomicBool,
    audio: AtomicBool,
}

impl LiveKinds {
    fn get(&self) -> RecordKinds {
        RecordKinds {
            metrics: self.metrics.load(Ordering::Relaxed),
            text: self.text.load(Ordering::Relaxed),
            audio: self.audio.load(Ordering::Relaxed),
        }
    }

    fn set(&self, kinds: RecordKinds) {
        self.metrics.store(kinds.metrics, Ordering::Relaxed);
        self.text.store(kinds.text, Ordering::Relaxed);
        self.audio.store(kinds.audio, Ordering::Relaxed);
    }
}

/// Records enabled kinds to the per-user data directory on a writer thread. Recording never
/// blocks the caller: when the writer falls behind, new events are dropped and counted.
pub struct Recorder {
    kinds: Arc<LiveKinds>,
    sender: Option<SyncSender<Message>>,
    writer: Option<JoinHandle<()>>,
    dropped: Arc<AtomicU64>,
    names: Mutex<Names>,
}

impl Recorder {
    /// A recorder that records nothing and creates nothing; [`set_kinds`](Self::set_kinds) does
    /// not change that.
    #[must_use]
    pub fn disabled() -> Self {
        Self {
            kinds: Arc::default(),
            sender: None,
            writer: None,
            dropped: Arc::default(),
            names: Mutex::default(),
        }
    }

    /// Records into [`dir`](Self::dir); nothing is created until a kind is on and written.
    ///
    /// # Errors
    /// Fails when the platform has no per-user data directory or the writer cannot start.
    pub fn per_user(kinds: RecordKinds) -> Result<Self, RecorderError> {
        Self::in_dir(kinds, Self::dir()?)
    }

    /// The folder [`per_user`](Self::per_user) records into. It holds nothing but recordings.
    ///
    /// # Errors
    /// Fails when the platform has no per-user data directory.
    pub fn dir() -> Result<PathBuf, RecorderError> {
        Ok(dirs::data_local_dir()
            .ok_or(RecorderError::NoDataDir)?
            .join("thalvi")
            .join("recordings"))
    }

    /// Records into `root`; files and directories appear on the first event written.
    ///
    /// # Errors
    /// Fails when the writer thread cannot start.
    pub fn in_dir(kinds: RecordKinds, root: impl Into<PathBuf>) -> Result<Self, RecorderError> {
        Self::start(kinds, root.into(), None)
    }

    fn start(
        kinds: RecordKinds,
        root: PathBuf,
        gate: Option<Receiver<()>>,
    ) -> Result<Self, RecorderError> {
        let (sender, receiver) = mpsc::sync_channel(QUEUE_CAPACITY);
        let writer = std::thread::Builder::new()
            .name("thalvi-recorder".to_owned())
            .spawn(move || {
                if let Some(gate) = gate {
                    let _ = gate.recv();
                }
                Writer::new(root).run(&receiver);
            })
            .map_err(RecorderError::Writer)?;
        let live = LiveKinds::default();
        live.set(kinds);
        Ok(Self {
            kinds: Arc::new(live),
            sender: Some(sender),
            writer: Some(writer),
            dropped: Arc::default(),
            names: Mutex::default(),
        })
    }

    /// Which kinds are on, so callers can skip work that only feeds a recording.
    #[must_use]
    pub fn kinds(&self) -> RecordKinds {
        self.kinds.get()
    }

    /// Switches kinds on or off for this recorder and the [`Metrics`] handles made from it.
    /// Events queued so far are written as they were queued. A caller that records a unit of work
    /// as a whole changes the kinds only between units.
    pub fn set_kinds(&self, kinds: RecordKinds) {
        if self.sender.is_some() {
            self.kinds.set(kinds);
        }
    }

    /// How many events were dropped because the writer fell behind.
    #[must_use]
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Queues one metrics line: time, event, `outcome`, the optional `duration` in milliseconds,
    /// and the keys of `fields` when it is a JSON object (`Value::Null` for none).
    pub fn metric(&self, event: Event, outcome: &str, duration: Option<Duration>, fields: Value) {
        self.metrics().metric(event, outcome, duration, fields);
    }

    /// A handle that records metrics and text without the recorder, for as long as the writer runs.
    #[must_use]
    pub fn metrics(&self) -> Metrics {
        Metrics {
            kinds: Arc::clone(&self.kinds),
            sender: self.sender.clone(),
            dropped: Arc::clone(&self.dropped),
        }
    }

    /// Names the folder for the dictation that begins now.
    pub fn begin(&self) -> Dictation {
        self.names
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .next(&ZonedDateTime::now())
    }

    /// Queues one line for the dictation's `text.txt`.
    pub fn text(&self, dictation: &Dictation, line: String) {
        self.metrics().text(dictation, line);
    }

    /// Queues the 16 kHz mono audio heard up to the wake as the dictation's `wake.wav`.
    pub fn wake_audio(&self, dictation: &Dictation, pcm: Vec<i16>) {
        self.audio(dictation, "wake.wav", pcm);
    }

    /// Queues the 16 kHz mono audio of the capture as the dictation's `speech.wav`.
    pub fn speech(&self, dictation: &Dictation, pcm: Vec<i16>) {
        self.audio(dictation, "speech.wav", pcm);
    }

    fn audio(&self, dictation: &Dictation, name: &'static str, pcm: Vec<i16>) {
        if self.kinds().audio {
            self.send(Message::Audio {
                dictation: dictation.clone(),
                name,
                pcm,
            });
        }
    }

    fn send(&self, message: Message) {
        send(self.sender.as_ref(), &self.dropped, message);
    }

    /// Writes everything queued so far and stops the writer; call once at shutdown.
    pub async fn finish(mut self) {
        let dropped = self.dropped();
        if dropped > 0 {
            tracing::info!(dropped, "recording events dropped");
        }
        if let (Some(sender), Some(writer)) = (self.sender.take(), self.writer.take()) {
            let _ = tokio::task::spawn_blocking(move || {
                let _ = sender.send(Message::Shutdown);
                let _ = writer.join();
            })
            .await;
        }
    }
}

fn send(sender: Option<&SyncSender<Message>>, dropped: &AtomicU64, message: Message) {
    let Some(sender) = sender else {
        return;
    };
    if sender.try_send(message).is_err() && dropped.fetch_add(1, Ordering::Relaxed) == 0 {
        tracing::warn!("recording events are being dropped because the writer is behind");
    }
}

/// Records metrics and text like [`Recorder`] for one that does not own the recorder.
#[derive(Clone)]
pub struct Metrics {
    kinds: Arc<LiveKinds>,
    sender: Option<SyncSender<Message>>,
    dropped: Arc<AtomicU64>,
}

impl Metrics {
    /// Queues one metrics line: time, event, `outcome`, the optional `duration` in milliseconds,
    /// and the keys of `fields` when it is a JSON object (`Value::Null` for none).
    pub fn metric(&self, event: Event, outcome: &str, duration: Option<Duration>, fields: Value) {
        if !self.kinds.get().metrics {
            return;
        }
        let mut line = json!({"ts_ms": now_ms(), "event": event.name(), "outcome": outcome});
        if let Some(duration) = duration {
            line["duration_ms"] = json!(duration.as_secs_f64() * 1000.0);
        }
        send(
            self.sender.as_ref(),
            &self.dropped,
            Message::Metric(finish_line(line, fields)),
        );
    }

    /// Queues one line for the dictation's `text.txt`.
    pub fn text(&self, dictation: &Dictation, line: String) {
        if self.kinds.get().text {
            send(
                self.sender.as_ref(),
                &self.dropped,
                Message::Text {
                    dictation: dictation.clone(),
                    line,
                },
            );
        }
    }

    /// Records that `model` was unloaded, which `took` this long, and the memory in bytes that the process with
    /// the model held `before` and `after`.
    pub(crate) fn unloaded(
        &self,
        model: &str,
        took: Duration,
        before: Option<u64>,
        after: Option<u64>,
    ) {
        self.metric(
            Event::ModelUnload,
            "ok",
            Some(took),
            json!({"model": model, "memory_before_bytes": before, "memory_after_bytes": after}),
        );
    }

    /// Records how long a dictation `waited` for `model` to load again, and whether it did.
    pub(crate) fn reload_wait(&self, model: &str, waited: Duration, ok: bool) {
        self.metric(
            Event::ReloadWait,
            if ok { "ok" } else { "error" },
            Some(waited),
            json!({"model": model}),
        );
    }
}

fn finish_line(mut line: Value, fields: Value) -> String {
    if let (Some(target), Value::Object(extra)) = (line.as_object_mut(), fields) {
        target.extend(extra);
    }
    line.to_string()
}

struct Writer {
    root: PathBuf,
    failed: bool,
}

impl Writer {
    fn new(root: PathBuf) -> Self {
        Self {
            root,
            failed: false,
        }
    }

    fn run(&mut self, receiver: &Receiver<Message>) {
        for message in receiver {
            let result = match message {
                Message::Shutdown => break,
                Message::Metric(line) => self.metric(line),
                Message::Text { dictation, line } => self.text(&dictation, &line),
                Message::Audio {
                    dictation,
                    name,
                    pcm,
                } => self.audio(&dictation, name, &pcm),
            };
            if let Err(error) = result
                && !self.failed
            {
                self.failed = true;
                tracing::warn!(%error, "recording write failed; later failures are not reported");
            }
        }
    }

    fn metric(&self, mut line: String) -> io::Result<()> {
        line.push('\n');
        let path = self.root.join("metrics.jsonl");
        let _log = METRICS_LOG.lock().unwrap_or_else(PoisonError::into_inner);
        private::create_dir(&self.root)?;
        let mut file = private::open_append(&path)?;
        if file.metadata()?.len() + line.len() as u64 > LOG_LIMIT {
            drop(file);
            let first = backup(&path, 1);
            if first.exists() {
                std::fs::rename(&first, backup(&path, 2))?;
            }
            std::fs::rename(&path, first)?;
            file = private::open_append(&path)?;
        }
        file.write_all(line.as_bytes())
    }

    fn text(&self, dictation: &Dictation, line: &str) -> io::Result<()> {
        let dir = self.folder(dictation)?;
        writeln!(private::open_append(&dir.join("text.txt"))?, "{line}")
    }

    fn audio(&self, dictation: &Dictation, name: &str, pcm: &[i16]) -> io::Result<()> {
        let dir = self.folder(dictation)?;
        private::open_append(&dir.join(name))?.write_all(&wav(RECORDING_RATE, pcm))
    }

    fn folder(&self, dictation: &Dictation) -> io::Result<PathBuf> {
        let dir = self.root.join(dictation.to_string());
        private::create_dir(&dir)?;
        Ok(dir)
    }
}

fn backup(path: &Path, number: u8) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".{number}"));
    PathBuf::from(name)
}

/// 16-bit mono PCM at `rate` samples per second in a WAV container.
pub(crate) fn wav(rate: u32, pcm: &[i16]) -> Vec<u8> {
    let data_len = u32::try_from(pcm.len() * 2).unwrap_or(u32::MAX);
    let mut bytes = Vec::with_capacity(44 + pcm.len() * 2);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&data_len.saturating_add(36).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16_u32.to_le_bytes());
    bytes.extend_from_slice(&1_u16.to_le_bytes());
    bytes.extend_from_slice(&1_u16.to_le_bytes());
    bytes.extend_from_slice(&rate.to_le_bytes());
    bytes.extend_from_slice(&(rate * 2).to_le_bytes());
    bytes.extend_from_slice(&2_u16.to_le_bytes());
    bytes.extend_from_slice(&16_u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_len.to_le_bytes());
    for sample in pcm {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    bytes
}

/// Milliseconds since the Unix epoch, as `ts_ms` in the log.
#[must_use]
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        })
}

/// How far back [`summarize`] looks.
pub const SUMMARY_WINDOW: Duration = Duration::from_hours(24);

/// The delays and outcomes of one stage of a dictation.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct StageSummary {
    /// How many times the stage ran, whatever came of it.
    pub count: usize,
    /// How often each outcome came up.
    pub outcomes: BTreeMap<String, usize>,
    /// Percentiles of the time the stage took, nearest rank; `None` when no run took a measured time.
    pub p50_ms: Option<f64>,
    pub p95_ms: Option<f64>,
}

/// The stages of a dictation, each with its delays and outcomes.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Stages {
    /// Opening the recognizer.
    pub connect: StageSummary,
    /// The first speech to the first words.
    pub partial_lag: StageSummary,
    /// The last speech to a final result.
    #[serde(rename = "final")]
    pub final_lag: StageSummary,
    /// Typing or copying the text.
    pub delivery: StageSummary,
    /// The status that asked for the overlay to the first frame attached.
    pub overlay: StageSummary,
}

/// One recent dictation, as far as its capture-flow line says. It names the route and the source,
/// never the words.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RecentCapture {
    /// How the dictation was delivered, when the log says.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub route: Option<String>,
    /// How the capture ended: `ok`, `cancelled` or `failed`.
    pub outcome: String,
    /// Where the audio came from: `microphone` or `file`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// How many recent dictations [`Summary::recent`] keeps.
const RECENT_CAPTURES: usize = 3;

/// What `metrics.jsonl` says about the dictations of a recent window.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Summary {
    pub stages: Stages,
    /// How the captures ended.
    pub captures: BTreeMap<String, usize>,
    /// The last few dictations in the window, oldest first.
    pub recent: Vec<RecentCapture>,
}

/// A metrics log exists but could not be read.
#[derive(Debug, thiserror::Error)]
#[error("Thalvi couldn't read the metrics log.")]
pub struct UnreadableLog;

/// Summarizes the metrics in `dir` written within `window` before now.
///
/// Lines that are not metrics are skipped, so a damaged log still gives what can be read. A log
/// that is absent counts as empty; one that exists but can't be read fails the whole summary,
/// since counts without it would look complete.
///
/// # Errors
///
/// [`UnreadableLog`] when the current log or a rotated one can't be read.
pub fn summarize(dir: &Path, window: Duration) -> Result<Summary, UnreadableLog> {
    let since = now_ms().saturating_sub(u64::try_from(window.as_millis()).unwrap_or(u64::MAX));
    let path = dir.join("metrics.jsonl");
    let mut summary = Summary::default();
    let mut times: [Vec<f64>; 5] = Default::default();
    for file in [backup(&path, 2), backup(&path, 1), path] {
        let text = match std::fs::read_to_string(file) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => return Err(UnreadableLog),
        };
        for line in text.lines() {
            let Ok(line) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            if line["ts_ms"].as_u64().is_none_or(|at| at < since) {
                continue;
            }
            let outcome = line["outcome"].as_str().unwrap_or("unknown").to_owned();
            let stage = match line["event"].as_str() {
                Some("desktop_capture_flow") => {
                    *summary.captures.entry(outcome.clone()).or_default() += 1;
                    summary.recent.push(RecentCapture {
                        route: line["route"].as_str().map(str::to_owned),
                        outcome,
                        source: line["source"].as_str().map(str::to_owned),
                    });
                    summary
                        .recent
                        .drain(..summary.recent.len().saturating_sub(RECENT_CAPTURES));
                    continue;
                }
                Some("desktop_transcription_ready") => (&mut summary.stages.connect, 0),
                Some("desktop_partial_lag") => (&mut summary.stages.partial_lag, 1),
                Some("desktop_final_lag") => (&mut summary.stages.final_lag, 2),
                Some("desktop_host_call")
                    if matches!(line["call"].as_str(), Some("deliver" | "copy")) =>
                {
                    (&mut summary.stages.delivery, 3)
                }
                Some("desktop_overlay_shown") => (&mut summary.stages.overlay, 4),
                _ => continue,
            };
            stage.0.count += 1;
            *stage.0.outcomes.entry(outcome).or_default() += 1;
            if let Some(took) = line["duration_ms"].as_f64() {
                times[stage.1].push(took);
            }
        }
    }
    for (stage, mut took) in [
        &mut summary.stages.connect,
        &mut summary.stages.partial_lag,
        &mut summary.stages.final_lag,
        &mut summary.stages.delivery,
        &mut summary.stages.overlay,
    ]
    .into_iter()
    .zip(times)
    {
        took.sort_by(f64::total_cmp);
        stage.p50_ms = percentile(&took, 50);
        stage.p95_ms = percentile(&took, 95);
    }
    Ok(summary)
}

/// The nearest-rank percentile of sorted `values`.
fn percentile(values: &[f64], percent: usize) -> Option<f64> {
    let rank = (values.len() * percent).div_ceil(100).max(1);
    values.get(rank - 1).copied()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("thalvi-metrics-test-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            Self(dir)
        }

        /// The root the recorder will create on first write.
        fn root(&self) -> PathBuf {
            self.0.join("recordings")
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const ALL: RecordKinds = RecordKinds {
        metrics: true,
        text: true,
        audio: true,
    };

    const METRICS: RecordKinds = RecordKinds {
        metrics: true,
        text: false,
        audio: false,
    };

    fn lines(path: &Path) -> Vec<Value> {
        std::fs::read_to_string(path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    /// Every file and directory under `root`, relative, with the date and time elided.
    fn tree(root: &Path) -> BTreeSet<String> {
        fn walk(dir: &Path, prefix: &str, out: &mut BTreeSet<String>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries {
                let entry = entry.unwrap();
                let mut name = entry.file_name().to_string_lossy().into_owned();
                if name.len() == 10 && name.as_bytes()[4] == b'-' {
                    name = "<date>".to_owned();
                } else if name.len() == 8 && name.as_bytes()[2] == b'-' {
                    name = "<time>".to_owned();
                }
                let path = format!("{prefix}{name}");
                out.insert(path.clone());
                walk(&entry.path(), &format!("{path}/"), out);
            }
        }
        let mut out = BTreeSet::new();
        walk(root, "", &mut out);
        out
    }

    fn emit_everything(recorder: &Recorder) {
        let dictation = recorder.begin();
        recorder.metric(Event::CaptureFlow, "ok", None, Value::Null);
        recorder.text(&dictation, "heard: hello".to_owned());
        recorder.wake_audio(&dictation, vec![4]);
        recorder.speech(&dictation, vec![1, 2, 3]);
    }

    /// The one dictation folder under `root`.
    fn dictation_dir(root: &Path) -> PathBuf {
        let day = std::fs::read_dir(root)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.is_dir())
            .unwrap();
        std::fs::read_dir(day)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path()
    }

    fn set(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn event_names_keep_model_latency_and_perceived_latency_apart() {
        for (event, name) in [
            (Event::WakeLoad, "desktop_wake_load"),
            (Event::WakeInference, "desktop_wake_inference"),
            (Event::WakeNearMiss, "desktop_wake_near_miss"),
            (Event::WakeRefused, "desktop_wake_refused"),
            (Event::WakeNothing, "desktop_wake_nothing"),
            (Event::WakeReset, "desktop_wake_reset"),
            (Event::TranscriptionReady, "desktop_transcription_ready"),
            (Event::LiveStt, "desktop_live_stt"),
            (Event::LiveSttFirstText, "desktop_live_stt_first_text"),
            (Event::LiveSttDelta, "desktop_live_stt_delta"),
            (Event::SpeechLoad, "desktop_speech_load"),
            (Event::SpeechDownload, "desktop_speech_download"),
            (Event::WordList, "desktop_word_list"),
            (Event::LocalStt, "desktop_local_stt"),
            (Event::ReadyCue, "desktop_ready_cue"),
            (Event::Cue, "desktop_cue"),
            (Event::EndingState, "desktop_ending_state"),
            (Event::EndingPause, "desktop_ending_pause"),
            (Event::EndCue, "desktop_end_cue"),
            (Event::CaptureFlow, "desktop_capture_flow"),
            (Event::HoldStart, "desktop_hold_start"),
            (Event::HoldEnd, "desktop_hold_end"),
            (Event::HostCall, "desktop_host_call"),
            (Event::ClipboardRestore, "desktop_clipboard_restore"),
            (Event::Update, "desktop_update"),
            (Event::OverlayShown, "desktop_overlay_shown"),
        ] {
            assert_eq!(event.name(), name);
        }
    }

    #[test]
    fn folders_are_named_by_local_date_and_time_and_repeats_within_a_second_are_numbered() {
        let zone = jiff::tz::offset(-5).to_time_zone();
        let at = |second| {
            jiff::civil::date(2026, 11, 3)
                .at(23, 59, second, 0)
                .to_zoned_datetime(zone.clone())
                .unwrap()
        };
        let mut names = Names::default();
        let seen: Vec<_> = [58, 58, 58, 59]
            .into_iter()
            .map(|second| names.next(&at(second)).to_string())
            .collect();
        assert_eq!(
            seen,
            [
                "2026-11-03/23-59-58",
                "2026-11-03/23-59-58-2",
                "2026-11-03/23-59-58-3",
                "2026-11-03/23-59-59",
            ]
        );
    }

    #[tokio::test]
    async fn a_metric_line_carries_time_event_outcome_duration_and_fields() {
        let dir = TempDir::new("line");
        let recorder = Recorder::in_dir(METRICS, dir.root()).unwrap();
        recorder.metric(
            Event::Writing,
            "timeout",
            Some(Duration::from_micros(1500)),
            json!({"model": "m", "api": "openai"}),
        );
        recorder.metric(Event::EndingState, "pending", None, Value::Null);
        recorder.finish().await;

        let written = lines(&dir.root().join("metrics.jsonl"));
        assert_eq!(written.len(), 2);
        assert!(written[0]["ts_ms"].as_u64().unwrap() > 1_700_000_000_000);
        let mut first = written[0].clone();
        first.as_object_mut().unwrap().remove("ts_ms");
        assert_eq!(
            first,
            json!({
                "event": "desktop_writing", "outcome": "timeout",
                "duration_ms": 1.5, "model": "m", "api": "openai"
            })
        );
        let mut second = written[1].clone();
        second.as_object_mut().unwrap().remove("ts_ms");
        assert_eq!(
            second,
            json!({"event": "desktop_ending_state", "outcome": "pending"})
        );
    }

    #[tokio::test]
    async fn each_kind_writes_only_its_own_files_and_nothing_is_created_when_all_are_off() {
        let all = [
            "metrics.jsonl",
            "<date>",
            "<date>/<time>",
            "<date>/<time>/speech.wav",
            "<date>/<time>/text.txt",
            "<date>/<time>/wake.wav",
        ];
        for (tag, kinds, expected) in [
            ("off", RecordKinds::default(), set(&[])),
            ("metrics", METRICS, set(&["metrics.jsonl"])),
            (
                "text",
                RecordKinds {
                    text: true,
                    ..RecordKinds::default()
                },
                set(&["<date>", "<date>/<time>", "<date>/<time>/text.txt"]),
            ),
            (
                "audio",
                RecordKinds {
                    audio: true,
                    ..RecordKinds::default()
                },
                set(&[
                    "<date>",
                    "<date>/<time>",
                    "<date>/<time>/speech.wav",
                    "<date>/<time>/wake.wav",
                ]),
            ),
            ("all", ALL, set(&all)),
        ] {
            let dir = TempDir::new(tag);
            let recorder = Recorder::in_dir(kinds, dir.root()).unwrap();
            assert_eq!(recorder.kinds(), kinds);
            emit_everything(&recorder);
            recorder.finish().await;
            assert_eq!(tree(&dir.root()), expected, "{tag}");
        }
    }

    #[tokio::test]
    async fn changed_kinds_apply_to_later_events_only_including_through_earlier_handles() {
        let dir = TempDir::new("live-kinds");
        let recorder = Recorder::in_dir(METRICS, dir.root()).unwrap();
        let handle = recorder.metrics();
        let dictation = recorder.begin();
        handle.metric(Event::CaptureFlow, "before", None, Value::Null);
        recorder.text(&dictation, "before".to_owned());

        recorder.set_kinds(RecordKinds {
            text: true,
            ..RecordKinds::default()
        });
        handle.metric(Event::CaptureFlow, "after", None, Value::Null);
        recorder.text(&dictation, "after".to_owned());
        recorder.finish().await;

        let metrics = lines(&dir.root().join("metrics.jsonl"));
        assert_eq!(metrics.len(), 1);
        assert_eq!(metrics[0]["outcome"], "before");
        let text = std::fs::read_to_string(dictation_dir(&dir.root()).join("text.txt")).unwrap();
        assert_eq!(text, "after\n");
    }

    #[test]
    fn a_disabled_recorder_stays_off_when_kinds_are_set() {
        let recorder = Recorder::disabled();
        recorder.set_kinds(ALL);
        assert_eq!(recorder.kinds(), RecordKinds::default());
    }

    #[tokio::test]
    async fn a_dictation_folder_holds_its_lines_in_order_and_its_audio_as_wav_files() {
        let dir = TempDir::new("recordings");
        let recorder = Recorder::in_dir(ALL, dir.root()).unwrap();
        let dictation = recorder.begin();
        recorder.text(&dictation, "heard: hello".to_owned());
        recorder.text(&dictation, "cancelled".to_owned());
        recorder.speech(&dictation, vec![1, -2, 0x0304]);
        recorder.wake_audio(&dictation, vec![1, -2]);
        recorder.finish().await;

        let folder = dictation_dir(&dir.root());
        assert_eq!(
            std::fs::read_to_string(folder.join("text.txt")).unwrap(),
            "heard: hello\ncancelled\n"
        );
        assert_eq!(
            std::fs::read(folder.join("wake.wav")).unwrap(),
            wav(RECORDING_RATE, &[1, -2])
        );
        let wav_path = folder.join("speech.wav");
        let mut expected = Vec::new();
        expected.extend_from_slice(b"RIFF");
        expected.extend_from_slice(&42_u32.to_le_bytes());
        expected.extend_from_slice(b"WAVEfmt ");
        expected.extend_from_slice(&16_u32.to_le_bytes());
        expected.extend_from_slice(&[1, 0, 1, 0]);
        expected.extend_from_slice(&16_000_u32.to_le_bytes());
        expected.extend_from_slice(&32_000_u32.to_le_bytes());
        expected.extend_from_slice(&[2, 0, 16, 0]);
        expected.extend_from_slice(b"data");
        expected.extend_from_slice(&6_u32.to_le_bytes());
        expected.extend_from_slice(&[1, 0, 0xFE, 0xFF, 0x04, 0x03]);
        assert_eq!(std::fs::read(wav_path).unwrap(), expected);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn directories_are_private_to_the_user_and_files_readable_only_by_them() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new("modes");
        let recorder = Recorder::in_dir(ALL, dir.root()).unwrap();
        emit_everything(&recorder);
        recorder.finish().await;

        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let folder = dictation_dir(&dir.root());
        assert_eq!(mode(&dir.root()), 0o700);
        assert_eq!(mode(folder.parent().unwrap()), 0o700);
        assert_eq!(mode(&folder), 0o700);
        assert_eq!(mode(&dir.root().join("metrics.jsonl")), 0o600);
        for entry in std::fs::read_dir(&folder).unwrap() {
            assert_eq!(mode(&entry.unwrap().path()), 0o600);
        }
    }

    #[tokio::test]
    async fn restarting_appends_to_the_existing_log() {
        let dir = TempDir::new("append");
        for outcome in ["first", "second"] {
            let recorder = Recorder::in_dir(METRICS, dir.root()).unwrap();
            recorder.metric(Event::CaptureFlow, outcome, None, Value::Null);
            recorder.finish().await;
        }
        let outcomes: Vec<_> = lines(&dir.root().join("metrics.jsonl"))
            .iter()
            .map(|line| line["outcome"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(outcomes, ["first", "second"]);
    }

    #[tokio::test]
    async fn the_log_rotates_at_five_mebibytes_and_keeps_two_backups() {
        let dir = TempDir::new("rotate");
        let recorder = Recorder::in_dir(METRICS, dir.root()).unwrap();
        let padding = "x".repeat(4 * 1024 * 1024 + 512 * 1024);
        for n in 1..=4 {
            recorder.metric(
                Event::CaptureFlow,
                "ok",
                None,
                json!({"n": n, "padding": padding}),
            );
        }
        recorder.finish().await;

        let log = dir.root().join("metrics.jsonl");
        for (path, n) in [(log.clone(), 4), (backup(&log, 1), 3), (backup(&log, 2), 2)] {
            assert!(std::fs::metadata(&path).unwrap().len() <= LOG_LIMIT);
            let written = lines(&path);
            assert_eq!(written.len(), 1, "{}", path.display());
            assert_eq!(written[0]["n"], n, "{}", path.display());
        }
        assert!(!backup(&log, 3).exists());
    }

    #[tokio::test]
    async fn several_recorders_write_whole_lines_to_the_current_log_also_after_one_rotates_it() {
        let dir = TempDir::new("several");
        let log = dir.root().join("metrics.jsonl");
        let recorders: Vec<_> = (0..4)
            .map(|_| Recorder::in_dir(METRICS, dir.root()).unwrap())
            .collect();
        for _ in 0..200 {
            for recorder in &recorders {
                recorder.metric(Event::CaptureFlow, "before", None, Value::Null);
            }
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while std::fs::read_to_string(&log).map_or(0, |text| text.matches('\n').count()) < 800 {
            assert!(std::time::Instant::now() < deadline, "events are missing");
            std::thread::yield_now();
        }
        assert_eq!(lines(&log).len(), 800);

        let room = LOG_LIMIT - std::fs::metadata(&log).unwrap().len();
        let padding = "x".repeat(usize::try_from(room).unwrap() - 32);
        let mut file = private::open_append(&log).unwrap();
        writeln!(file, "{}", json!({ "padding": padding })).unwrap();
        for recorder in recorders {
            recorder.metric(Event::CaptureFlow, "after", None, Value::Null);
            recorder.finish().await;
        }

        let current = lines(&log);
        assert_eq!(current.len(), 4);
        assert!(current.iter().all(|line| line["outcome"] == "after"));
        assert_eq!(lines(&backup(&log, 1)).len(), 801);
        assert!(std::fs::metadata(backup(&log, 1)).unwrap().len() <= LOG_LIMIT);
    }

    #[tokio::test]
    async fn an_oversized_log_from_an_earlier_run_is_kept_as_a_backup() {
        let dir = TempDir::new("oversized");
        let log = dir.root().join("metrics.jsonl");
        std::fs::create_dir_all(dir.root()).unwrap();
        let padding = "x".repeat(5 * 1024 * 1024);
        let previous = format!("{}\n", json!({ "padding": padding }));
        std::fs::write(&log, &previous).unwrap();

        let recorder = Recorder::in_dir(METRICS, dir.root()).unwrap();
        recorder.metric(Event::CaptureFlow, "ok", None, Value::Null);
        recorder.finish().await;

        assert_eq!(std::fs::read_to_string(backup(&log, 1)).unwrap(), previous);
        let current = lines(&log);
        assert_eq!(current.len(), 1);
        assert_eq!(current[0]["event"], "desktop_capture_flow");
    }

    #[tokio::test]
    async fn a_writer_that_falls_behind_drops_new_events_instead_of_blocking() {
        let dir = TempDir::new("behind");
        let (release, gate) = mpsc::channel();
        let recorder = Recorder::start(METRICS, dir.root(), Some(gate)).unwrap();
        let extra = 10;
        for n in 0..QUEUE_CAPACITY + extra {
            recorder.metric(Event::WakeInference, "none", None, json!({"n": n}));
        }
        assert_eq!(recorder.dropped(), extra as u64);

        drop(release);
        recorder.finish().await;
        let written = lines(&dir.root().join("metrics.jsonl"));
        assert_eq!(written.len(), QUEUE_CAPACITY);
        assert_eq!(written[QUEUE_CAPACITY - 1]["n"], QUEUE_CAPACITY - 1);
    }

    /// Writes a day of mixed events, one older than the window and one that is not JSON.
    fn write_summary_log(dir: &TempDir) {
        let now = now_ms();
        let hour = 3_600_000_u64;
        let line = |at: u64, event: &str, outcome: &str, took: Option<f64>, call: Option<&str>| {
            let mut line = json!({"ts_ms": at, "event": event, "outcome": outcome});
            if let Some(took) = took {
                line["duration_ms"] = json!(took);
            }
            if let Some(call) = call {
                line["call"] = json!(call);
            }
            line.to_string()
        };
        let recent = now - hour;
        let mut lines = vec![
            line(
                recent,
                "desktop_transcription_ready",
                "error",
                Some(900.0),
                None,
            ),
            line(
                now - 25 * hour,
                "desktop_transcription_ready",
                "ok",
                Some(5000.0),
                None,
            ),
            line(recent, "desktop_capture_flow", "ok", Some(3000.0), None),
            line(recent, "desktop_capture_flow", "ok", Some(3000.0), None),
            line(
                recent,
                "desktop_capture_flow",
                "cancelled",
                Some(500.0),
                None,
            ),
            line(recent, "desktop_partial_lag", "ok", Some(300.0), None),
            line(recent, "desktop_final_lag", "ok", Some(400.0), None),
            line(
                recent,
                "desktop_host_call",
                "ok",
                Some(30.0),
                Some("deliver"),
            ),
            line(
                recent,
                "desktop_host_call",
                "ok",
                Some(50.0),
                Some("capture_target"),
            ),
            line(recent, "desktop_wake_inference", "ok", Some(1.0), None),
            "not json".to_owned(),
        ];
        for n in 1..=19 {
            lines.push(line(
                recent,
                "desktop_transcription_ready",
                "ok",
                Some(f64::from(n) * 10.0),
                None,
            ));
        }
        std::fs::write(dir.root().join("metrics.jsonl"), lines.join("\n")).unwrap();
    }

    #[tokio::test]
    async fn the_summary_gives_percentiles_per_stage_counts_outcomes_and_counts_overlay_shows() {
        let dir = TempDir::new("summary");
        std::fs::create_dir_all(dir.root()).unwrap();
        write_summary_log(&dir);

        let summary = summarize(&dir.root(), SUMMARY_WINDOW).unwrap();
        // 19 ok connects of 10..190 and one error of 900: 20 values, p50 is the 10th, p95 the 19th.
        assert_eq!(summary.stages.connect.count, 20);
        assert_eq!(
            summary.stages.connect.outcomes,
            BTreeMap::from([("error".to_owned(), 1), ("ok".to_owned(), 19)])
        );
        assert_eq!(
            (summary.stages.connect.p50_ms, summary.stages.connect.p95_ms),
            (Some(100.0), Some(190.0))
        );
        assert_eq!(
            (
                summary.stages.partial_lag.p50_ms,
                summary.stages.partial_lag.p95_ms
            ),
            (Some(300.0), Some(300.0))
        );
        assert_eq!(summary.stages.final_lag.p50_ms, Some(400.0));
        assert_eq!(
            summary.stages.delivery.count, 1,
            "only the delivering host call"
        );
        assert_eq!(summary.stages.delivery.p95_ms, Some(30.0));
        assert_eq!(
            summary.captures,
            BTreeMap::from([("cancelled".to_owned(), 1), ("ok".to_owned(), 2)])
        );

        let dir = TempDir::new("overlay-shown");
        let recorder = Recorder::in_dir(METRICS, dir.root()).unwrap();
        recorder.metric(
            Event::OverlayShown,
            "ok",
            Some(Duration::from_millis(40)),
            Value::Null,
        );
        recorder.metric(
            Event::OverlayShown,
            "The status overlay could not open a layer surface: Hyprland did not place it.",
            Some(Duration::from_millis(1_000)),
            Value::Null,
        );
        recorder.finish().await;

        let written = self::lines(&dir.root().join("metrics.jsonl"));
        assert_eq!(written.len(), 2, "one line per show");
        assert_eq!(written[0]["event"], "desktop_overlay_shown");
        assert_eq!(written[0]["outcome"], "ok");
        assert_eq!(written[0]["duration_ms"], 40.0);
        assert!(written[0]["ts_ms"].as_u64().unwrap() > 1_700_000_000_000);

        let overlay_summary = summarize(&dir.root(), SUMMARY_WINDOW).unwrap();
        assert_eq!(overlay_summary.stages.overlay.count, 2);
        assert_eq!(
            overlay_summary.stages.overlay.outcomes.get("ok").copied(),
            Some(1)
        );
        assert_eq!(
            (
                overlay_summary.stages.overlay.p50_ms,
                overlay_summary.stages.overlay.p95_ms
            ),
            (Some(40.0), Some(1_000.0))
        );
    }

    #[test]
    fn the_summary_keeps_the_last_few_captures_and_never_their_words() {
        let dir = TempDir::new("recent");
        std::fs::create_dir_all(dir.root()).unwrap();
        let now = now_ms();
        let flow = |n: u64, outcome: &str, route: Option<&str>| {
            let mut line = json!({
                "ts_ms": now + n,
                "event": "desktop_capture_flow",
                "outcome": outcome,
                "source": "file",
                "text": "the words that were said",
            });
            if let Some(route) = route {
                line["route"] = json!(route);
            }
            line.to_string()
        };
        let lines = [
            flow(1, "ok", Some("paste")),
            flow(2, "cancelled", None),
            flow(3, "ok", Some("submit")),
            flow(4, "failed", Some("paste")),
        ];
        std::fs::write(dir.root().join("metrics.jsonl"), lines.join("\n")).unwrap();
        let summary = summarize(&dir.root(), SUMMARY_WINDOW).unwrap();
        let recent = serde_json::to_value(&summary.recent).unwrap();
        assert_eq!(
            recent,
            json!([
                {"outcome": "cancelled", "source": "file"},
                {"route": "submit", "outcome": "ok", "source": "file"},
                {"route": "paste", "outcome": "failed", "source": "file"},
            ])
        );
        assert!(!recent.to_string().contains("words"));
    }

    #[test]
    fn a_log_that_cannot_be_read_fails_the_summary_but_an_absent_or_damaged_one_does_not() {
        type Files<'a> = Vec<(u8, Option<&'a [u8]>)>;
        let ok_line = json!({"ts_ms": now_ms(), "event": "desktop_capture_flow", "outcome": "ok"})
            .to_string();
        let damaged = format!("not json\n{ok_line}\n{{");
        let one_capture = Some(BTreeMap::from([("ok".to_owned(), 1)]));
        let none = Some(BTreeMap::new());
        // `None` content is a directory, which can't be read as a file on any platform.
        let cases: [(&str, Files, _); 7] = [
            ("all absent", vec![], none.clone()),
            ("readable and empty", vec![(0, Some(b""))], none),
            (
                "malformed lines skipped",
                vec![(0, Some(damaged.as_bytes()))],
                one_capture.clone(),
            ),
            ("invalid UTF-8", vec![(0, Some(b"\xff\xfe"))], None),
            ("unreadable current log", vec![(0, None)], None),
            (
                "unreadable rotated log beside a good current one",
                vec![(1, None), (0, Some(ok_line.as_bytes()))],
                None,
            ),
            (
                "rotated log is counted",
                vec![(2, Some(ok_line.as_bytes()))],
                one_capture,
            ),
        ];
        for (label, files, expected) in cases {
            let dir = TempDir::new("unreadable");
            std::fs::create_dir_all(dir.root()).unwrap();
            let log = dir.root().join("metrics.jsonl");
            for (number, contents) in files {
                let path = if number == 0 {
                    log.clone()
                } else {
                    backup(&log, number)
                };
                match contents {
                    Some(bytes) => std::fs::write(path, bytes).unwrap(),
                    None => std::fs::create_dir(path).unwrap(),
                }
            }
            let summary = summarize(&dir.root(), SUMMARY_WINDOW);
            assert_eq!(
                summary.ok().map(|summary| summary.captures),
                expected,
                "{label}"
            );
        }
    }
}
