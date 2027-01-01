//! Owns the streaming speech recognizer seam and the 16 to 24 kHz upsampler used by direct recognizers.

pub mod echo;
pub mod prefix;

pub use thalvi_asr::FinalTranscript;

use std::{
    future::Future,
    sync::{
        Arc, LazyLock, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use tokio::sync::{mpsc, oneshot, watch};
use tokio_tungstenite::tungstenite;

use crate::config::DesktopConfig;
use crate::device::Step;
use crate::frame::{FRAME_SAMPLES, Frame};
use crate::models::ModelError;
use crate::report::UserError;
use crate::secondary::Language;

/// Samples in one frame after upsampling to 24 kHz.
pub const UPSAMPLED_SAMPLES: usize = FRAME_SAMPLES / 2 * 3;

/// Text the recognizer produced; a `Final` arms an ending at once, a `Partial` once it stays quiet.
#[derive(Clone, Debug, PartialEq)]
pub enum RecognizerEvent {
    Partial(String),
    Final(FinalTranscript),
    /// Every result for the audio the hold's end signal covered has been sent, including any
    /// text the model held back until it heard the end.
    Ended,
}

/// One ordered observation. Local decoders report progress even on a silent batch.
#[derive(Debug, PartialEq)]
pub enum Observation {
    Arrival(RecognizerEvent),
    Decoded {
        position: Duration,
        event: Option<RecognizerEvent>,
    },
}

impl Observation {
    pub(crate) fn event(self) -> Option<RecognizerEvent> {
        match self {
            Self::Arrival(event) => Some(event),
            Self::Decoded { event, .. } => event,
        }
    }
}

/// Where an entry recognizes speech, as errors and notices name it.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Place {
    /// A recognizer that speaks the realtime ASR protocol, reached directly.
    Direct(String),
    OnDevice(String),
}

/// The live entry that recognizes dictation, named for the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpeechSource {
    name: String,
    place: Place,
}

impl SpeechSource {
    /// A recognizer reached directly at `address`.
    #[must_use]
    pub fn direct(name: &str, address: String) -> Self {
        Self {
            name: name.to_owned(),
            place: Place::Direct(address),
        }
    }

    /// The model on this computer; `model` is its name or folder.
    #[must_use]
    pub fn on_device(name: &str, model: String) -> Self {
        Self {
            name: name.to_owned(),
            place: Place::OnDevice(model),
        }
    }

    /// The entry's name in Settings.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Whether the entry runs on this computer.
    #[must_use]
    pub fn is_on_device(&self) -> bool {
        matches!(self.place, Place::OnDevice(_))
    }

    /// Names what is not working, for the start of a sentence.
    pub(crate) fn subject(&self) -> String {
        let named = self.to_string();
        let mut letters = named.chars();
        letters
            .next()
            .map(|first| first.to_uppercase().chain(letters).collect())
            .unwrap_or(named)
    }

    /// What to do about it, naming the setting.
    pub(crate) fn fix(&self) -> &'static str {
        match self.place {
            Place::Direct(_) => {
                "Check that it is running, or fix its address under Settings → Providers."
            }
            Place::OnDevice(_) => {
                "Wait for it to finish loading, or pick another under Settings → Speech & spelling."
            }
        }
    }

    /// What the entry should be when it answers something else than a speech connection.
    fn expected(&self) -> &'static str {
        match self.place {
            Place::Direct(_) => "a realtime speech recognizer",
            Place::OnDevice(_) => "a speech model",
        }
    }
}

impl std::fmt::Display for SpeechSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = &self.name;
        match &self.place {
            Place::Direct(address) => write!(f, "the speech server \"{name}\" at {address}"),
            Place::OnDevice(model) => write!(f, "the speech model \"{name}\" ({model})"),
        }
    }
}

/// Why connecting to the server failed, as plain words.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ConnectFailure {
    #[error("connection refused")]
    Refused,
    #[error("timed out")]
    TimedOut,
    #[error("network or host unreachable")]
    Unreachable,
    #[error("it answered HTTP {0} instead of a speech connection")]
    Rejected(u16),
    #[error("the secure connection failed")]
    Tls,
    #[error("network error")]
    Other,
}

impl ConnectFailure {
    pub(crate) fn of(error: &tungstenite::Error) -> Self {
        use std::io::ErrorKind;
        match error {
            tungstenite::Error::Io(io) => match io.kind() {
                ErrorKind::ConnectionRefused => Self::Refused,
                ErrorKind::TimedOut => Self::TimedOut,
                ErrorKind::NetworkUnreachable | ErrorKind::HostUnreachable => Self::Unreachable,
                _ => Self::Other,
            },
            tungstenite::Error::Http(response) => Self::Rejected(response.status().as_u16()),
            tungstenite::Error::Tls(_) => Self::Tls,
            _ => Self::Other,
        }
    }
}

/// The technical text behind a failure, kept for the error report.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct Detail(pub String);

/// What kind of OpenAI-compatible transcription failure the user needs to fix.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TranscriptionFailure {
    /// The endpoint could not be reached.
    Unreachable,
    /// The endpoint did not answer before the request deadline.
    Timeout,
    /// The endpoint rejected the request with an HTTP error status.
    HttpStatus,
    /// The endpoint reported an error inside its answer.
    ServerError,
    /// The endpoint replied with a body that did not match its transcription API.
    BadReply,
}

/// A failure the user can be told about in plain words; `Display` says what failed, why and
/// what to do, naming the entry.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RecognizerError {
    #[error("Thalvi could not securely connect to {speech}. {problem} Nothing was delivered.")]
    Certificate {
        speech: SpeechSource,
        problem: crate::report::CertificateProblem,
    },
    #[error("Thalvi could not reach {speech} ({reason}). {}", speech.fix())]
    Unreachable {
        speech: SpeechSource,
        reason: ConnectFailure,
        #[source]
        detail: Detail,
    },
    #[error(
        "{} closed the connection. Nothing was delivered. Check that it is still running.",
        speech.subject()
    )]
    Dropped { speech: SpeechSource },
    #[error(
        "{} did not answer in time. Nothing was delivered. {}",
        speech.subject(),
        speech.fix()
    )]
    TimedOut { speech: SpeechSource },
    #[error(
        "{} sent something Thalvi did not understand. Check that its address under Settings → Providers is {}.",
        speech.subject(),
        speech.expected()
    )]
    NotUnderstood { speech: SpeechSource },
    /// The entry refused the session or reported a failure, in its own words.
    #[error("{} reported a problem: {message}", speech.subject())]
    Reported {
        speech: SpeechSource,
        message: String,
    },
    /// A transcription endpoint failed; the full message accompanies a short classified headline.
    #[error("{message}")]
    Transcription {
        failure: TranscriptionFailure,
        message: String,
    },
    /// A speech model that could not be provided; the headline is the model error's own.
    #[error("{message}")]
    Model { headline: String, message: String },
    /// The model on this computer fell `lag` behind the microphone, further than a capture may.
    #[error("This computer can't keep up with {model}. Nothing was delivered.")]
    Behind { model: String, lag: Duration },
    /// Text the recognizer wrote for the user itself.
    #[error("{0}")]
    Said(String),
}

impl UserError for RecognizerError {
    fn headline(&self) -> String {
        match self {
            Self::Certificate { .. } => "Server certificate problem",
            Self::Unreachable { .. } => "Can't reach speech server — Settings",
            Self::Dropped { .. } => "Speech server hung up — Settings",
            Self::TimedOut { .. } => "Speech server timed out — Settings",
            Self::NotUnderstood { .. } => "Bad speech server reply — Settings",
            Self::Model { headline, .. } => return headline.clone(),
            Self::Reported { .. } | Self::Said(_) => "Speech recognition failed — Settings",
            Self::Transcription { failure, .. } => match failure {
                TranscriptionFailure::Unreachable => "Can't reach speech server — Settings",
                TranscriptionFailure::Timeout => "Speech server timed out — Settings",
                TranscriptionFailure::HttpStatus | TranscriptionFailure::ServerError => {
                    "Speech server error — Settings"
                }
                TranscriptionFailure::BadReply => "Bad speech server reply — Settings",
            },
            Self::Behind { model, .. } => return format!("{model} is too slow"),
        }
        .to_owned()
    }
}

impl From<ModelError> for RecognizerError {
    fn from(error: ModelError) -> Self {
        Self::Model {
            headline: error.headline(),
            message: error.to_string(),
        }
    }
}

impl RecognizerError {
    #[must_use]
    pub fn said(message: impl Into<String>) -> Self {
        Self::Said(message.into())
    }
}

/// How long a buffering session gets for its final after the capture ends, unless its own request
/// timeout says otherwise.
const BUFFERED_FINAL_WAIT: Duration = Duration::from_secs(11);

/// How long the engine waits past a request's own timeout, so that timeout's error is the one shown.
pub(crate) const FINAL_MARGIN: Duration = Duration::from_secs(1);

/// How long after the release a streaming session's final may take before its capture is ended
/// with what has arrived. Measured headless on the server recognizer, the last word was in the text
/// by 200 ms in every run.
pub const RELEASE_LIMIT: Duration = Duration::from_millis(250);

/// The same wait for a session whose final re-hears the end of the stretch: that decode measured
/// 235-397 ms on a loaded machine, and only Parakeet's replaying decoder needs it.
pub const REPLAYED_RELEASE_LIMIT: Duration = Duration::from_millis(400);

/// One open recognition stream; it exists only after the recognizer said it is ready.
pub trait RecognizerSession: Send {
    /// Whether audio is buffered until the user ends the capture; the answer never changes over the
    /// session's life.
    fn buffers_audio(&self) -> bool {
        false
    }

    /// How long a buffering session may take for its final once the capture has ended.
    fn final_wait(&self) -> Duration {
        BUFFERED_FINAL_WAIT
    }

    /// How long a streaming session's final may take after the release before the engine pastes
    /// the tentative text instead.
    fn release_limit(&self) -> Duration {
        RELEASE_LIMIT
    }

    /// Whether audio sent before the release is still waiting to be recognized. A session that
    /// cannot tell says no, and its release keeps the limit.
    fn behind(&self) -> bool {
        false
    }

    /// Whether the final just received accounts for all input before release. A streaming
    /// server can confirm one phrase without knowing how much audio is still outstanding.
    fn final_completes_input(&self) -> bool {
        !self.behind()
    }

    /// Whether a hold release needs generated silence frames to flush the last word and reach an
    /// endpoint. True for streaming servers without an end-of-input message; false for sessions
    /// that flush themselves on [`input_ended`](Self::input_ended).
    fn needs_release_silence(&self) -> bool {
        true
    }

    /// The hold's key came up after the audio sent so far: only that audio is owed a result, not
    /// the release flush that follows it.
    fn hold_released(&mut self) {}

    /// The release flush has been sent: the hold's audio is complete. A session that holds text
    /// back answers with [`RecognizerEvent::Ended`] once it has produced the result for all of it; no other
    /// session ever answers it, a buffered one included. The engine sends no frame after it.
    fn input_ended(&mut self) {}

    /// Signals that all audio for a buffered capture has arrived. The engine sends no frame after it.
    fn finish_audio(&mut self) -> impl Future<Output = Result<(), RecognizerError>> + Send {
        std::future::ready(Ok(()))
    }

    /// Sends one 16 kHz frame.
    fn send_frame(
        &mut self,
        frame: &Frame,
    ) -> impl Future<Output = Result<(), RecognizerError>> + Send;

    /// Waits for the next text event; safe to drop and call again, which loses no event and repeats
    /// none, and asks a buffered session's backend for nothing more. When the backend fails it
    /// returns `Err` in bounded time, never `Ended`. A buffered session gives no `Final` before
    /// [`finish_audio`](Self::finish_audio) (a preview is a `Partial`) and exactly one `Final` or one
    /// `Err` after it.
    fn next_event(
        &mut self,
    ) -> impl Future<Output = Result<RecognizerEvent, RecognizerError>> + Send;

    /// Reads the same stream as `next_event`, including ordered decoder progress.
    fn next_observation(
        &mut self,
    ) -> impl Future<Output = Result<Observation, RecognizerError>> + Send {
        let next = self.next_event();
        async move { next.await.map(Observation::Arrival) }
    }

    /// The language the recognizer detected for this capture, once it reports one; none when its
    /// API carries no language.
    fn language(&self) -> Option<Language> {
        None
    }

    /// Whether the latest final transcript was cut short at the server's length limit.
    fn length_stop(&self) -> bool {
        false
    }

    /// Abandons the capture and releases the stream; best effort. The backend gets no further frame
    /// or request, and a request in flight is abandoned.
    fn cancel(self) -> impl Future<Output = ()> + Send;

    /// Ends the stream normally and releases it; best effort.
    fn close(self) -> impl Future<Output = ()> + Send;
}

pub trait Recognizer: Send + Sync {
    type Session: RecognizerSession;

    /// An already loaded, on-device stream for the audio overlay. Never connects to a server.
    fn audio_preview(&self) -> Option<crate::local::AudioPreview> {
        None
    }

    /// Resolves once the recognizer is ready for audio.
    fn connect(&self) -> impl Future<Output = Result<Self::Session, RecognizerError>> + Send;

    /// The steps of the model load a [`connect`](Self::connect) waits for, for a recognizer that
    /// loads a model on this computer; a dictation then waits as long as the load reads from disk.
    /// None for a server, whose connection is abandoned after a fixed time.
    fn loading(&self) -> Option<watch::Receiver<Step>> {
        None
    }

    /// Drops every model loaded on this computer to free its memory; the next [`connect`](Self::connect) loads it
    /// again. Says whether there was one.
    fn unload(&self) -> bool {
        false
    }

    /// Applies settings that did not rebuild the engine, so a recognizer can prepare work they
    /// enabled; most recognizers ignore them.
    fn retune(&mut self, _config: &DesktopConfig) -> impl Future<Output = ()> + Send {
        std::future::ready(())
    }
}

/// Taps of the 16 to 24 kHz interpolation filter, at the 48 kHz rate between up by 3 and down by 2.
const TAPS: usize = 145;
/// Taps that meet an input sample for any one output sample.
const PHASE_TAPS: usize = TAPS.div_ceil(3);
/// Input samples an output still needs from earlier frames.
const HISTORY: usize = PHASE_TAPS - 1;

static PHASES: LazyLock<[[f32; PHASE_TAPS]; 3]> = LazyLock::new(phases);

/// A Blackman-windowed sinc cutting at 8 kHz, split by phase: flat to 7 kHz, images 75 dB down from 9 kHz.
#[expect(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    reason = "tap indices are tiny, and f32 holds the taps to well below a 16-bit step"
)]
fn phases() -> [[f32; PHASE_TAPS]; 3] {
    let centre = (TAPS - 1) as f64 / 2.0;
    let kernel: Vec<f64> = (0..TAPS)
        .map(|k| {
            let x = std::f64::consts::PI * (k as f64 - centre) / 3.0;
            let sinc = if 2 * k == TAPS - 1 { 1.0 } else { x.sin() / x };
            let angle = std::f64::consts::TAU * k as f64 / (TAPS - 1) as f64;
            sinc * (0.42 - 0.5 * angle.cos() + 0.08 * (2.0 * angle).cos())
        })
        .collect();
    let gain = 3.0 / kernel.iter().sum::<f64>();
    let mut phases = [[0.0; PHASE_TAPS]; 3];
    for (k, tap) in kernel.iter().enumerate() {
        phases[k % 3][k / 3] = (tap * gain) as f32;
    }
    phases
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "float to integer casts saturate, so loud input clips"
)]
fn to_i16(sample: f32) -> i16 {
    sample.round() as i16
}

/// Converts a 16 kHz stream to 24 kHz: up by 3, a low-pass filter, down by 2, carrying the filter's input across frames.
pub struct Upsampler {
    // Boxed so the sessions and futures that hold one stay small.
    samples: Box<[i16; HISTORY + FRAME_SAMPLES]>,
}

impl Default for Upsampler {
    fn default() -> Self {
        Self {
            samples: Box::new([0; HISTORY + FRAME_SAMPLES]),
        }
    }
}

impl Upsampler {
    /// Upsamples the next frame; the output lags the input by the filter's 1.5 ms so every frame yields exactly [`UPSAMPLED_SAMPLES`].
    pub fn push(&mut self, frame: &Frame) -> [i16; UPSAMPLED_SAMPLES] {
        self.samples.copy_within(FRAME_SAMPLES.., 0);
        self.samples[HISTORY..].copy_from_slice(frame);
        let mut out = [0; UPSAMPLED_SAMPLES];
        for (m, out) in out.iter_mut().enumerate() {
            // Output m sits at 48 kHz sample 2m, which meets input samples on one phase of the filter.
            let phase = 2 * m % 3;
            let newest = HISTORY + (2 * m - phase) / 3;
            let sum: f32 = PHASES[phase]
                .iter()
                .zip(self.samples[newest - HISTORY..=newest].iter().rev())
                .map(|(tap, &sample)| tap * f32::from(sample))
                .sum();
            *out = to_i16(sum);
        }
        out
    }
}

/// What a [`FakeRecognizer`] was asked to do, in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FakeCall {
    Frame(Box<Frame>),
    FinishAudio,
    Cancel,
    Close,
}

type ReadySlot = Arc<Mutex<Option<oneshot::Receiver<Result<(), RecognizerError>>>>>;
type EventsSlot = Arc<Mutex<Option<mpsc::UnboundedReceiver<Result<Observation, RecognizerError>>>>>;

/// A scripted recognizer for tests; [`FakeControl`] drives it.
pub struct FakeRecognizer {
    ready: ReadySlot,
    events: EventsSlot,
    calls: Arc<Mutex<Vec<FakeCall>>>,
    preview_requested: Arc<AtomicBool>,
    stalled: Arc<AtomicBool>,
    buffers: Arc<AtomicBool>,
    flushes_on_end: Arc<AtomicBool>,
    ended_calls: Arc<AtomicU64>,
    final_wait_ms: Arc<AtomicU64>,
    release_limit_ms: Arc<AtomicU64>,
    behind: Arc<AtomicBool>,
    language: Arc<Mutex<Option<Language>>>,
    length_stop: Arc<AtomicBool>,
    load: Option<watch::Receiver<Step>>,
}

/// Test-side handle of a [`FakeRecognizer`].
pub struct FakeControl {
    ready: Option<oneshot::Sender<Result<(), RecognizerError>>>,
    events: mpsc::UnboundedSender<Result<Observation, RecognizerError>>,
    slots: (ReadySlot, EventsSlot),
    calls: Arc<Mutex<Vec<FakeCall>>>,
    preview_requested: Arc<AtomicBool>,
    stalled: Arc<AtomicBool>,
    buffers: Arc<AtomicBool>,
    flushes_on_end: Arc<AtomicBool>,
    ended_calls: Arc<AtomicU64>,
    final_wait_ms: Arc<AtomicU64>,
    release_limit_ms: Arc<AtomicU64>,
    behind: Arc<AtomicBool>,
    language: Arc<Mutex<Option<Language>>>,
    length_stop: Arc<AtomicBool>,
    load: Option<watch::Sender<Step>>,
}

/// The stream a [`FakeRecognizer`] hands out once ready.
pub struct FakeSession {
    events: mpsc::UnboundedReceiver<Result<Observation, RecognizerError>>,
    calls: Arc<Mutex<Vec<FakeCall>>>,
    stalled: Arc<AtomicBool>,
    buffers: Arc<AtomicBool>,
    flushes_on_end: Arc<AtomicBool>,
    ended_calls: Arc<AtomicU64>,
    final_wait_ms: Arc<AtomicU64>,
    release_limit_ms: Arc<AtomicU64>,
    behind: Arc<AtomicBool>,
    language: Arc<Mutex<Option<Language>>>,
    length_stop: Arc<AtomicBool>,
}

impl FakeRecognizer {
    /// `connect` stays pending until [`FakeControl::ready`] or [`FakeControl::fail`] is called.
    #[must_use]
    pub fn new() -> (Self, FakeControl) {
        Self::with_load(None)
    }

    /// Like [`new`](Self::new), but loading a model on this computer: `connect` waits for the load,
    /// which starts at [`Step::Reading`] and moves with [`FakeControl::step`].
    #[must_use]
    pub fn on_device() -> (Self, FakeControl) {
        Self::with_load(Some(watch::channel(Step::Reading)))
    }

    fn with_load(
        load: Option<(watch::Sender<Step>, watch::Receiver<Step>)>,
    ) -> (Self, FakeControl) {
        let (load_tx, load_rx) = load.unzip();
        let (ready_tx, ready_rx) = oneshot::channel();
        let (events_tx, events_rx) = mpsc::unbounded_channel();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let preview_requested = Arc::new(AtomicBool::new(false));
        let stalled = Arc::new(AtomicBool::new(false));
        let buffers = Arc::new(AtomicBool::new(false));
        let flushes_on_end = Arc::new(AtomicBool::new(false));
        let ended_calls = Arc::new(AtomicU64::new(0));
        let final_wait_ms = Arc::new(AtomicU64::new(
            u64::try_from(BUFFERED_FINAL_WAIT.as_millis()).unwrap_or(u64::MAX),
        ));
        let release_limit_ms = Arc::new(AtomicU64::new(
            u64::try_from(RELEASE_LIMIT.as_millis()).unwrap_or(u64::MAX),
        ));
        let behind = Arc::new(AtomicBool::new(false));
        let ready = Arc::new(Mutex::new(Some(ready_rx)));
        let events = Arc::new(Mutex::new(Some(events_rx)));
        let language = Arc::new(Mutex::new(None));
        let length_stop = Arc::new(AtomicBool::new(false));
        (
            Self {
                ready: Arc::clone(&ready),
                events: Arc::clone(&events),
                calls: Arc::clone(&calls),
                preview_requested: Arc::clone(&preview_requested),
                stalled: Arc::clone(&stalled),
                buffers: Arc::clone(&buffers),
                flushes_on_end: Arc::clone(&flushes_on_end),
                ended_calls: Arc::clone(&ended_calls),
                final_wait_ms: Arc::clone(&final_wait_ms),
                release_limit_ms: Arc::clone(&release_limit_ms),
                behind: Arc::clone(&behind),
                language: Arc::clone(&language),
                length_stop: Arc::clone(&length_stop),
                load: load_rx,
            },
            FakeControl {
                ready: Some(ready_tx),
                events: events_tx,
                slots: (ready, events),
                calls,
                preview_requested,
                stalled,
                buffers,
                flushes_on_end,
                ended_calls,
                final_wait_ms,
                release_limit_ms,
                behind,
                language,
                length_stop,
                load: load_tx,
            },
        )
    }
}

fn take<T>(slot: &Mutex<Option<T>>) -> Option<T> {
    slot.lock().unwrap_or_else(PoisonError::into_inner).take()
}

fn fake_dropped() -> RecognizerError {
    RecognizerError::said("Speech recognition disconnected. Nothing was delivered.")
}

impl Recognizer for FakeRecognizer {
    type Session = FakeSession;

    async fn connect(&self) -> Result<FakeSession, RecognizerError> {
        let (Some(ready), Some(events)) = (take(&self.ready), take(&self.events)) else {
            return Err(RecognizerError::said("The fake recognizer connects once."));
        };
        ready.await.map_err(|_| fake_dropped())??;
        Ok(FakeSession {
            events,
            calls: Arc::clone(&self.calls),
            stalled: Arc::clone(&self.stalled),
            buffers: Arc::clone(&self.buffers),
            flushes_on_end: Arc::clone(&self.flushes_on_end),
            ended_calls: Arc::clone(&self.ended_calls),
            final_wait_ms: Arc::clone(&self.final_wait_ms),
            release_limit_ms: Arc::clone(&self.release_limit_ms),
            behind: Arc::clone(&self.behind),
            language: Arc::clone(&self.language),
            length_stop: Arc::clone(&self.length_stop),
        })
    }

    fn audio_preview(&self) -> Option<crate::local::AudioPreview> {
        self.preview_requested.store(true, Ordering::Relaxed);
        None
    }

    fn loading(&self) -> Option<watch::Receiver<Step>> {
        self.load.clone()
    }
}

impl FakeControl {
    /// Whether the engine asked for a local preview, even if none was available.
    #[must_use]
    pub fn preview_requested(&self) -> bool {
        self.preview_requested.load(Ordering::Relaxed)
    }

    /// Moves the load of an [`on_device`](FakeRecognizer::on_device) recognizer to `step`.
    pub fn step(&self, step: Step) {
        if let Some(load) = &self.load {
            load.send_replace(step);
        }
    }

    /// Lets the recognizer connect once more, to a fresh session this control then drives; the
    /// calls log carries over.
    pub fn connect_again(&mut self) {
        let (ready_tx, ready_rx) = oneshot::channel();
        let (events_tx, events_rx) = mpsc::unbounded_channel();
        *self.slots.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(ready_rx);
        *self.slots.1.lock().unwrap_or_else(PoisonError::into_inner) = Some(events_rx);
        self.ready = Some(ready_tx);
        self.events = events_tx;
    }

    pub fn ready(&mut self) {
        if let Some(ready) = self.ready.take() {
            let _ = ready.send(Ok(()));
        }
    }

    pub fn fail(&mut self, message: &str) {
        if let Some(ready) = self.ready.take() {
            let _ = ready.send(Err(RecognizerError::said(message)));
        }
    }

    pub fn emit(&self, event: Result<RecognizerEvent, RecognizerError>) {
        let _ = self.events.send(event.map(Observation::Arrival));
    }

    /// Queues a local worker result at the supplied decoded-audio position.
    pub fn decoded(&self, position: Duration, event: Option<RecognizerEvent>) {
        let _ = self
            .events
            .send(Ok(Observation::Decoded { position, event }));
    }

    /// The language the session reports for the capture, as a recognizer that detects one does.
    pub fn heard_language(&self, language: Option<Language>) {
        *self.language.lock().unwrap_or_else(PoisonError::into_inner) = language;
    }

    /// Whether the session reports that the speech server cut its latest final short.
    pub fn length_stop(&self, length_stop: bool) {
        self.length_stop.store(length_stop, Ordering::Relaxed);
    }

    /// From now on frames are accepted but never finish sending, as when the server stops reading.
    pub fn stall_sends(&self) {
        self.stalled.store(true, Ordering::Relaxed);
    }

    pub fn buffer_audio(&self) {
        self.buffers.store(true, Ordering::Relaxed);
    }

    /// How long the buffering session says its final may take after the capture ends.
    pub fn final_wait(&self, wait: Duration) {
        let millis = u64::try_from(wait.as_millis()).unwrap_or(u64::MAX);
        self.final_wait_ms.store(millis, Ordering::Relaxed);
    }

    /// How long the streaming session says its final may take after the release.
    pub fn release_limit(&self, wait: Duration) {
        let millis = u64::try_from(wait.as_millis()).unwrap_or(u64::MAX);
        self.release_limit_ms.store(millis, Ordering::Relaxed);
    }

    /// Marks this session as flushing itself on [`RecognizerSession::input_ended`], so a release
    /// sends no synthetic silence frames.
    pub fn flushes_on_end(&self) {
        self.flushes_on_end.store(true, Ordering::Relaxed);
    }

    /// How many times [`RecognizerSession::input_ended`] was called on the session.
    #[must_use]
    pub fn input_ended_calls(&self) -> u64 {
        self.ended_calls.load(Ordering::Relaxed)
    }

    /// Whether the session reports that audio from before the release is still unanswered.
    pub fn behind(&self, behind: bool) {
        self.behind.store(behind, Ordering::Relaxed);
    }

    /// Everything the session was asked to do so far.
    pub fn calls(&self) -> Vec<FakeCall> {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl FakeSession {
    fn record(&self, call: FakeCall) {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(call);
    }
}

impl RecognizerSession for FakeSession {
    fn buffers_audio(&self) -> bool {
        self.buffers.load(Ordering::Relaxed)
    }

    fn final_wait(&self) -> Duration {
        Duration::from_millis(self.final_wait_ms.load(Ordering::Relaxed))
    }

    fn release_limit(&self) -> Duration {
        Duration::from_millis(self.release_limit_ms.load(Ordering::Relaxed))
    }

    fn behind(&self) -> bool {
        self.behind.load(Ordering::Relaxed)
    }

    fn needs_release_silence(&self) -> bool {
        !self.flushes_on_end.load(Ordering::Relaxed)
    }

    fn input_ended(&mut self) {
        self.ended_calls.fetch_add(1, Ordering::Relaxed);
    }

    fn language(&self) -> Option<Language> {
        *self.language.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn length_stop(&self) -> bool {
        self.length_stop.load(Ordering::Relaxed)
    }

    #[expect(
        clippy::unused_async_trait_impl,
        reason = "The fake only records the call in memory."
    )]
    async fn finish_audio(&mut self) -> Result<(), RecognizerError> {
        self.record(FakeCall::FinishAudio);
        Ok(())
    }

    fn send_frame(
        &mut self,
        frame: &Frame,
    ) -> impl Future<Output = Result<(), RecognizerError>> + Send {
        self.record(FakeCall::Frame(Box::new(*frame)));
        let stalled = self.stalled.load(Ordering::Relaxed);
        async move {
            if stalled {
                std::future::pending::<()>().await;
            }
            Ok(())
        }
    }

    async fn next_event(&mut self) -> Result<RecognizerEvent, RecognizerError> {
        loop {
            if let Some(event) = self.next_observation().await?.event() {
                return Ok(event);
            }
        }
    }

    async fn next_observation(&mut self) -> Result<Observation, RecognizerError> {
        let event = self
            .events
            .recv()
            .await
            .unwrap_or_else(|| Err(fake_dropped()));
        if matches!(
            &event,
            Ok(Observation::Arrival(RecognizerEvent::Ended)
                | Observation::Decoded {
                    event: Some(RecognizerEvent::Ended),
                    ..
                })
        ) {
            self.behind.store(false, Ordering::Relaxed);
        }
        event
    }

    fn cancel(self) -> impl Future<Output = ()> + Send {
        self.record(FakeCall::Cancel);
        std::future::ready(())
    }

    fn close(self) -> impl Future<Output = ()> + Send {
        self.record(FakeCall::Close);
        std::future::ready(())
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Error as IoError, ErrorKind};

    use super::*;

    fn http(status: u16) -> tungstenite::Error {
        let response = tungstenite::http::Response::builder()
            .status(status)
            .body(None)
            .unwrap();
        tungstenite::Error::Http(Box::new(response))
    }

    #[test]
    fn a_failed_connection_is_told_apart_and_says_what_to_fix() {
        let speech = SpeechSource::direct("Office", "ws://127.0.0.1:9".to_owned());
        let cases = [
            (
                tungstenite::Error::Io(IoError::from(ErrorKind::ConnectionRefused)),
                ConnectFailure::Refused,
                "connection refused",
            ),
            (
                tungstenite::Error::Io(IoError::from(ErrorKind::TimedOut)),
                ConnectFailure::TimedOut,
                "timed out",
            ),
            (
                tungstenite::Error::Io(IoError::from(ErrorKind::HostUnreachable)),
                ConnectFailure::Unreachable,
                "network or host unreachable",
            ),
            (
                tungstenite::Error::Io(IoError::from(ErrorKind::PermissionDenied)),
                ConnectFailure::Other,
                "network error",
            ),
            (
                http(404),
                ConnectFailure::Rejected(404),
                "it answered HTTP 404 instead of a speech connection",
            ),
            (
                tungstenite::Error::Tls(tungstenite::error::TlsError::InvalidDnsName),
                ConnectFailure::Tls,
                "the secure connection failed",
            ),
        ];
        for (error, reason, words) in cases {
            assert_eq!(ConnectFailure::of(&error), reason, "{error}");
            let failure = RecognizerError::Unreachable {
                speech: speech.clone(),
                reason,
                detail: Detail(error.to_string()),
            };
            assert_eq!(
                failure.to_string(),
                format!(
                    "Thalvi could not reach the speech server \"Office\" at ws://127.0.0.1:9 ({words}). Check that it is running, or fix its address under Settings → Providers."
                )
            );
            assert_eq!(
                std::error::Error::source(&failure).map(ToString::to_string),
                Some(error.to_string())
            );
        }
    }

    #[test]
    fn a_reply_that_is_not_speech_says_what_the_address_should_be() {
        let cases = [
            (
                SpeechSource::direct("Office", "ws://127.0.0.1:9".to_owned()),
                "Check that its address under Settings → Providers is a realtime speech recognizer.",
            ),
            (
                SpeechSource::on_device("Offline", "nemotron_160ms".to_owned()),
                "Check that its address under Settings → Providers is a speech model.",
            ),
        ];
        for (speech, expected) in cases {
            let words = RecognizerError::NotUnderstood { speech }.to_string();
            assert!(words.ends_with(expected), "{words}");
        }
    }
}
