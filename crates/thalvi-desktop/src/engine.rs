//! Coordinates wake scoring, voice activity, cues, the recognizer and the silence timer into typed capture outcomes.
//!
//! One `!Send` owner runs on a current-thread runtime and `LocalSet`, so the voice activity and
//! wake detectors never cross a thread and every timer follows the runtime's clock.

mod audio_hold;
mod conclude;
pub mod control;
mod drive;
pub mod fakes;
mod finish;
mod frames;
mod interrupt;
mod listen;
mod live;
mod outcome;
mod release;
mod screen;
mod start;
mod submit_preview;
mod write;

use std::cell::Cell;
use std::collections::VecDeque;
use std::future::{Future, pending};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{Mutex, watch};
use tokio::task::JoinSet;
use tokio::time::Instant;

use crate::audio::{AudioError, Frames, InputGate};
use crate::capture::{CaptureLimits, CaptureRoute, EndingPauses, Endings, QuietWindow};
use crate::config::{DesktopConfig, Script};
use crate::cues::{Cue, CueEngine, CueError, CueTiming, Cues, Mic};
use crate::entries::LiveKind;
use crate::frame::{FRAME_SAMPLES, Frame, Queued};
use crate::hold::{Cutoff, KeyState, Presses, Refusal};
use crate::metrics::{Dictation, RecordKinds, Recorder};
use crate::models::CatalogSpeech;
use crate::recognizer::{Recognizer, RecognizerSession, SpeechSource};
use crate::replacements::Replacements;
use crate::secondary::Language;
use crate::secondary::client::ProviderClient;
use crate::spoken;
use crate::style::Style;
use crate::transducer::SpeechChoice;
use crate::vad::VadDetector;
use crate::wake::{WakeEngine, WakeError, WakeFrame};
use crate::writing::Writing;
pub use audio_hold::{AudioClip, AudioHold, AudioHoldOutcome};
pub use finish::{Captured, Cleanup, FinishCancel, Finishing, Settled};
use live::{Live, Started, Woke};
pub use outcome::{CaptureError, CaptureOutcome, ListenError};
pub use screen::{Screen, UntilLocked};
pub use submit_preview::{ConfirmedSubmit, PreviewError, SubmitPreview};

/// How long the wake cue and a recognizer that is not loading a model have to be ready before the capture is abandoned.
pub const READY_TIMEOUT: Duration = Duration::from_secs(8);

/// How long a pending ending may go without microphone audio before the capture fails.
const MIC_WATCHDOG: Duration = Duration::from_millis(250);

/// How long any capture may go without microphone audio before it fails.
const MIC_TIMEOUT: Duration = Duration::from_secs(3);

/// Consecutive speech frames, 240 ms, that make audio held back during a pending ending count as
/// the user continuing.
const CONTINUATION_FRAMES: u8 = 3;

/// Audio after a word by which an on-device model has put it in its text. Nemotron Streaming held a
/// lone "oh" or "and" back for up to 1.76 s of the quiet after it.
const WORD_SETTLES: Duration = Duration::from_secs(2);

/// Voice frames, 240 ms, that make a buffered capture worth a whole-clip recognizer call.
const VOICE_FRAMES: u8 = 3;

/// Leading silence kept before voice, 25 frames or 2 s: a silent hold cannot grow without bound.
const LEADING_SILENCE_FRAMES: usize = 25;

/// The shortest hold of the dictation key that dictates; a shorter one is a slip of the finger.
pub const MIN_HOLD: Duration = Duration::from_millis(300);

/// Silence sent at release, 800 ms: enough for the recognizer to finish the last word and
/// reach its endpoint, so a final comes without waiting for real audio.
const RELEASE_SILENCE_FRAMES: usize = 10;

/// How long Submit waits for the overlay to confirm that the full review text is on screen.
const PREVIEW_WAIT: Duration = Duration::from_secs(1);

static RELEASE_SILENCE: [Frame; RELEASE_SILENCE_FRAMES] =
    [[0i16; FRAME_SAMPLES]; RELEASE_SILENCE_FRAMES];

/// How long a released hold keeps waiting while its recognizer is still hearing audio from before
/// the release; then it pastes what it has and says the end may be missing.
pub const FINISH_LIMIT: Duration = Duration::from_secs(15);

/// What a hold says when [`FINISH_LIMIT`] ran out before its recognizer caught up.
const RELEASE_BOUND_NOTE: &str =
    "The speech model was still catching up, so the end of the dictation may be missing.";

/// Frames in one wake level window, 2 s.
const LEVEL_WINDOW: u64 = 25;

/// How long a wake level window lasts.
const LEVEL_SPAN: Duration = Duration::from_secs(2);

/// Frames of microphone audio kept for the wake clip, 2 s.
const WAKE_CLIP_FRAMES: usize = 25;

/// Pre-roll frames kept from `wake_clip` on an immediate key press (6 × 80 ms = 480 ms),
/// so starting to speak as the key goes down does not lose the first word.
const HOLD_PREROLL_FRAMES: usize = 6;

/// The sample peak from which a wake level window counts as activity.
const ACTIVITY_PEAK: u16 = 1_000;

/// The head's context, 1.28 s: the last frames whose peak a wake must reach.
const WAKE_FLOOR_FRAMES: usize = 16;

/// The sample peak below which a wake is too quiet to be speech at the microphone. Real wakes
/// peaked at 2,073 or more and faint false wakes at 1,152 or less.
const WAKE_FLOOR_PEAK: u16 = 1_500;

/// Microphone frames in order.
pub trait FrameSource {
    /// Waits for the next frame; safe to drop and call again.
    fn next(&mut self) -> impl Future<Output = Result<Queued, AudioError>>;

    /// A known failure, even while frames queued before it are still readable.
    fn failure(&mut self) -> Option<AudioError> {
        None
    }

    /// Resolves once the screen is locked; never for a source that does not follow it.
    fn locked(&mut self) -> impl Future<Output = ()> {
        pending()
    }

    /// Whether the frames now come from a file rather than a microphone.
    fn fed(&self) -> bool {
        false
    }
}

impl FrameSource for Frames {
    async fn next(&mut self) -> Result<Queued, AudioError> {
        Frames::next(self).await
    }

    fn failure(&mut self) -> Option<AudioError> {
        Frames::failure(self)
    }
}

/// Scores microphone frames for the wake words.
pub trait WakeDetector {
    /// Scores the next frame.
    ///
    /// # Errors
    /// Fails when the wake models cannot score.
    fn process(&mut self, frame: &Frame) -> Result<WakeFrame, WakeError>;

    /// Forgets the audio so far.
    fn reset(&mut self);
}

impl WakeDetector for WakeEngine {
    fn process(&mut self, frame: &Frame) -> Result<WakeFrame, WakeError> {
        WakeEngine::process(self, frame)
    }

    fn reset(&mut self) {
        WakeEngine::reset(self);
    }
}

/// Plays one cue to its end.
pub trait CuePlayer {
    /// Resolves when the cue has finished or failed; dropping the future cuts the cue short. The
    /// timing is none when the cue never reached the output. With [`Mic::Muted`] the microphone
    /// hears nothing while it plays.
    fn play(&self, cue: Cue, mic: Mic)
    -> impl Future<Output = Result<Option<CueTiming>, CueError>>;

    /// The latest cue's first-sample timing if it was called at or after `since`.
    fn timing_since(&self, since: std::time::Instant) -> Option<CueTiming>;

    /// Replaces the output kept for the next cue, after the sound system may have dropped it.
    fn renew(&self);
}

/// Plays cues on the default output through [`CueEngine`].
pub struct CpalCuePlayer(pub(crate) Arc<CueEngine>);

impl CpalCuePlayer {
    /// Mutes `gate` while a [`Mic::Muted`] cue plays.
    #[must_use]
    pub fn new(gate: InputGate) -> Self {
        let engine = Arc::new(CueEngine::new(gate));
        let warming = Arc::clone(&engine);
        tokio::task::spawn_blocking(move || warming.warm_up());
        Self(engine)
    }
}

/// Stops the cue that is playing unless disarmed.
struct StopOnDrop(Option<Arc<CueEngine>>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        if let Some(engine) = self.0.take() {
            engine.stop();
        }
    }
}

impl CuePlayer for CpalCuePlayer {
    fn timing_since(&self, since: std::time::Instant) -> Option<CueTiming> {
        self.0.timing_since(since)
    }

    fn renew(&self) {
        let engine = Arc::clone(&self.0);
        tokio::task::spawn_blocking(move || engine.renew());
    }

    async fn play(&self, cue: Cue, mic: Mic) -> Result<Option<CueTiming>, CueError> {
        let called = std::time::Instant::now();
        let engine = Arc::clone(&self.0);
        let mut stop = StopOnDrop(Some(Arc::clone(&self.0)));
        let played = tokio::task::spawn_blocking(move || engine.play(cue, mic, called)).await;
        stop.0 = None;
        // A panic in the playback thread leaves the output in an unknown state.
        played.unwrap_or(Err(CueError::Stalled))
    }
}

/// What the engine does with a wake word, for the caller to act on.
#[derive(Debug, PartialEq, Eq)]
pub enum WakeTrigger {
    /// The caller binds its capture target, then calls [`Engine::capture`].
    Capture,
    /// A key that starts a capture went down: the caller binds its capture target, then calls
    /// [`Engine::capture`], which ends with a Hold key's release or a Stop or Toggle press.
    Key,
    /// Record only this press, optionally binding T3 for a paste on release.
    Audio(AudioHold),
    /// The paste-last key went down: the caller pastes a dictation again, by what the key does until
    /// its release; nothing is captured.
    PasteLast(Cutoff),
}

/// What the engine is doing right now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EngineState {
    Listening,
    /// The wake cue plays while the recognizer connects.
    StartingCapture,
    /// The wake cue has played and the dictation waits for the speech model to be read from disk;
    /// what the user says is kept.
    LoadingModel,
    /// Ephemeral words for the overlay alone. None when recording without a local preview.
    RecordingAudio {
        preview: Option<String>,
    },
    Capturing {
        committed: String,
        partial: Option<String>,
        /// Something the user should know that did not stop the capture; it stays until the next
        /// words are heard, and holds none of what was said.
        notice: Option<String>,
    },
    PendingEnding {
        route: CaptureRoute,
        /// What will be delivered.
        text: String,
        /// The quiet pause has not started because the user is still speaking.
        waiting_for_quiet: bool,
        /// For Submit, the overlay's report that the full text is on screen.
        preview: Option<SubmitPreview>,
    },
    TranscribingLive {
        route: CaptureRoute,
    },
    /// A released hold whose recognizer was still behind: it is finishing the words said before
    /// the release.
    Finishing {
        route: CaptureRoute,
    },
    /// The writing model is putting the words into proper text; `text` is the newest
    /// 16 KiB of what has streamed in.
    Writing {
        text: String,
    },
    /// The writing model is cleaning a dictation before it is pasted; the reply is pasted whole.
    CleaningUp,
    /// The writing model is reasoning and has written no text yet.
    Thinking,
    /// The app-owned chat runtime is loading, independently of generation.
    StartingChat {
        again: bool,
    },
}

/// Capture feedback that needs to reach the desktop in order.
pub enum Feedback<'a> {
    State(&'a EngineState),
    /// A key press was refused and needs its own overlay headline.
    KeyRefused(Refusal),
    /// A normal streaming release before the overlay would show a finishing state.
    StreamingHoldReleased,
}

/// Whether the live recognizer is Parakeet, which leaves out an English ending spoken after another language.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndingListener {
    Parakeet,
    Other,
}

/// The part of the engine other threads may hold: cancel a capture and watch the state.
#[derive(Clone)]
pub struct EngineHandle {
    cancel: Arc<watch::Sender<u64>>,
    state: watch::Receiver<EngineState>,
    level: watch::Receiver<f32>,
}

impl EngineHandle {
    /// Cancels the capture in progress; does nothing while listening.
    pub fn cancel(&self) {
        self.cancel
            .send_modify(|count| *count = count.wrapping_add(1));
    }

    #[must_use]
    pub fn state(&self) -> watch::Receiver<EngineState> {
        self.state.clone()
    }

    /// The loudness of the latest frame while listening or capturing, 0 to 1; 0 otherwise.
    #[must_use]
    pub fn level(&self) -> watch::Receiver<f32> {
        self.level.clone()
    }
}

/// Loudness of `frame`: its RMS from -60 dBFS (0) to -10 dBFS (1).
fn loudness(frame: &Frame) -> f32 {
    let energy: f64 = frame.iter().map(|&s| f64::from(s).powi(2)).sum();
    #[expect(clippy::cast_precision_loss, reason = "a frame length is exact in f64")]
    let samples = FRAME_SAMPLES as f64;
    let rms = (energy / samples).sqrt();
    let db = 20.0 * (rms / 32_768.0).max(1e-9).log10();
    #[expect(clippy::cast_possible_truncation, reason = "a level between 0 and 1")]
    let level = ((db + 60.0) / 50.0).clamp(0.0, 1.0) as f32;
    level
}

/// What the engine runs on.
pub struct Parts<R, W, C> {
    pub recognizer: R,
    pub wake: W,
    pub cues: C,
    /// The gate of the microphone `frames` come from.
    pub gate: InputGate,
    pub http: ProviderClient,
    pub chat: Option<crate::chat::Chat>,
    /// Whether the dictation key is down.
    pub hold: watch::Receiver<KeyState>,
    /// Tells the user about something that did not stop the capture.
    pub notice: Box<dyn Fn(&str)>,
    /// Tells the app every state and quiet streaming release in order.
    pub status: Box<dyn Fn(Feedback<'_>)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ListenState {
    Stopped,
    Active,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum LengthStop {
    #[default]
    No,
    Yes,
}

/// The local formatting rules for settled dictation text.
struct FinalTextRules {
    replacements: Replacements,
    numbers_as_digits: bool,
    spoken: spoken::Options,
    style: Style,
    words: Vec<String>,
    language_hint: Option<Language>,
    apps: std::collections::BTreeMap<String, crate::host::App>,
}

/// Wake listening and capture, owning everything they share.
pub struct Engine<R, W, C> {
    recognizer: R,
    wake: W,
    cues: Rc<C>,
    ending_cues: JoinSet<()>,
    /// Whether the latest capture is over for the engine, so that the end of its cue opens the
    /// microphone.
    ended: Rc<Cell<bool>>,
    cues_on: Cues,
    gate: InputGate,
    vad: VadDetector,
    /// The non-strict detector decides whether a buffered capture has enough voice to be sent.
    gate_vad: VadDetector,
    endings: Endings,
    pauses: EndingPauses,
    scripts: Vec<Script>,
    limits: CaptureLimits,
    writing: Option<Writing>,
    final_text_rules: Rc<FinalTextRules>,
    /// The language of the capture's words: the entry hint until the recognizer reports the
    /// language it detected.
    language: Option<Language>,
    /// Whether the speech server cut a transcript short in the latest capture.
    length_stop: LengthStop,
    chat: Option<Rc<Mutex<crate::chat::Chat>>>,
    speech: SpeechSource,
    /// The live recognizer's bearing on an ending spoken in another language.
    ending_listener: EndingListener,
    http: ProviderClient,
    recorder: Recorder,
    notice: Rc<dyn Fn(&str)>,
    status: Rc<dyn Fn(Feedback<'_>)>,
    state: watch::Sender<EngineState>,
    level: watch::Sender<f32>,
    /// Cancels the previous ending cue before the next capture consumes this version.
    cancel_tx: Arc<watch::Sender<u64>>,
    cancel: watch::Receiver<u64>,
    level_frames: u64,
    level_activity: bool,
    capture_threshold: f32,
    /// Whether the wake word starts a capture; off, idle audio is not scored at all.
    wake_words: bool,
    /// Whether the previous frame's wake was refused as too quiet.
    refused: bool,
    /// The wake word that opened the next capture.
    woke: Option<Woke>,
    /// The window the capture in progress was bound to, for choosing a writing prompt.
    writing_window: Option<crate::host::WindowApp>,
    /// The latest frames scored while listening.
    wake_clip: VecDeque<Queued>,
    key: Presses,
    listening: ListenState,
    /// The hold that opened the next capture.
    held: Option<Started>,
    /// How the latest hold ended, when the key decided it.
    hold_end: Option<&'static str>,
    /// How long the latest hold's key was down, once it came up.
    held_for: Option<Duration>,
    /// The presses of the dictation key that started nothing, until the caller takes them.
    ignored: Vec<Refusal>,
    /// What the cleanup of the capture in progress came to.
    cleanup: Cleanup,
    /// That the end of the last hold may be missing, until the caller takes it to show beside the
    /// paste.
    release_note: Option<String>,
    /// The latest capture's name, until the caller takes it to keep beside the text.
    dictation: Option<Dictation>,
}

async fn until(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => pending().await,
    }
}

fn publish_state(
    state: &watch::Sender<EngineState>,
    status: &dyn Fn(Feedback<'_>),
    next: &EngineState,
) {
    let changed = state.send_if_modified(|current| {
        if current == next {
            return false;
        }
        *current = next.clone();
        true
    });
    if changed {
        status(Feedback::State(next));
    }
}

fn millis(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

fn cue_name(cue: Cue) -> &'static str {
    match cue {
        Cue::Wake => "wake",
        Cue::Provisional => "provisional",
        Cue::Cancelled => "cancelled",
        Cue::Accepted => "accepted",
        Cue::Error => "error",
    }
}

impl<R, W, C> Engine<R, W, C>
where
    R: Recognizer + 'static,
    R::Session: 'static,
    W: WakeDetector,
    C: CuePlayer + 'static,
{
    #[must_use]
    pub fn new(
        parts: Parts<R, W, C>,
        config: &DesktopConfig,
        recorder: Recorder,
    ) -> (Self, EngineHandle) {
        let (state, state_rx) = watch::channel(EngineState::Listening);
        let (level, level_rx) = watch::channel(0.0);
        let (cancel_tx, cancel) = watch::channel(0);
        let cancel_tx = Arc::new(cancel_tx);
        let handle = EngineHandle {
            cancel: Arc::clone(&cancel_tx),
            state: state_rx,
            level: level_rx,
        };
        let engine = Self {
            recognizer: parts.recognizer,
            wake: parts.wake,
            cues: Rc::new(parts.cues),
            ending_cues: JoinSet::new(),
            ended: Rc::default(),
            cues_on: config.cues,
            gate: parts.gate,
            vad: VadDetector::new(),
            gate_vad: VadDetector::new(),
            endings: config.endings.clone(),
            pauses: config.ending_pause,
            scripts: config.scripts.clone(),
            limits: config.capture_limits,
            writing: config.writing.clone(),
            final_text_rules: Rc::new(FinalTextRules {
                replacements: config.stt.replacements.clone(),
                numbers_as_digits: config
                    .writing
                    .as_ref()
                    .is_none_or(Writing::numbers_as_digits),
                spoken: config
                    .writing
                    .as_ref()
                    .map_or_else(spoken::Options::default, Writing::spoken_commands),
                style: config
                    .writing
                    .as_ref()
                    .map_or_else(Style::default, Writing::style),
                words: config.stt.phrases.phrases().to_vec(),
                language_hint: config.stt.entries.active_live().language(),
                apps: config.apps.clone(),
            }),
            language: config.stt.entries.active_live().language(),
            length_stop: LengthStop::No,
            chat: parts.chat.map(|chat| Rc::new(Mutex::new(chat))),
            speech: config.speech_source(),
            ending_listener: if matches!(
                &config.stt.entries.active_live().kind,
                LiveKind::OnDevice(SpeechChoice::Catalog(CatalogSpeech::ParakeetTdtV3))
            ) {
                EndingListener::Parakeet
            } else {
                EndingListener::Other
            },
            http: parts.http,
            recorder,
            notice: Rc::from(parts.notice),
            status: Rc::from(parts.status),
            state,
            level,
            cancel_tx,
            cancel,
            level_frames: 0,
            level_activity: false,
            capture_threshold: config.wake.capture().threshold.get(),
            wake_words: config.wake.enabled(),
            refused: false,
            woke: None,
            writing_window: None,
            wake_clip: VecDeque::new(),
            key: Presses::new(parts.hold),
            listening: ListenState::Stopped,
            held: None,
            hold_end: None,
            held_for: None,
            ignored: Vec::new(),
            cleanup: Cleanup::default(),
            release_note: None,
            dictation: None,
        };
        (engine, handle)
    }

    /// Stops and removes the local chat model between captures.
    ///
    /// # Errors
    /// Why its file could not be deleted.
    pub async fn remove_chat(&mut self) -> std::io::Result<()> {
        if let Some(chat) = &self.chat {
            return chat.lock().await.remove().await;
        }
        let store = crate::models::ModelStore::per_user().map_err(std::io::Error::other)?;
        crate::chat::remove_model(&store, &crate::chat::Build::Cpu.files()).await
    }

    /// Unloads the speech model and stops the local chat child between captures; the next capture and the next
    /// write start them again. Says whether there was anything to free.
    pub fn free_memory(&mut self) -> bool {
        let speech = self.recognizer.unload();
        let metrics = self.recorder.metrics();
        // A locked child is being started to finish some words, so it is not idle.
        let chat = (self.chat.as_ref())
            .and_then(|chat| chat.try_lock().ok())
            .is_some_and(|mut chat| chat.stop(&metrics));
        speech || chat
    }

    /// The recorder the engine writes to, for the caller's own events.
    #[must_use]
    pub fn recorder(&self) -> &Recorder {
        &self.recorder
    }

    /// Changes what is recorded from the next [`listen`](Self::listen) on. Taking `&mut self` keeps
    /// it from running during a capture, which finishes under the kinds it started with.
    pub fn set_recordings(&mut self, kinds: RecordKinds) {
        self.recorder.set_kinds(kinds);
    }

    /// Switches the wake word on or off from the next [`listen`](Self::listen) on; the hold keys
    /// work either way. Taking `&mut self` keeps it from running during a capture.
    pub fn set_wake_words(&mut self, on: bool) {
        self.wake_words = on;
    }

    /// Applies a settings change that kept the current engine to its recognizer.
    pub async fn retune(&mut self, config: &DesktopConfig) {
        self.recognizer.retune(config).await;
    }

    /// What a hold released while its recognizer was still behind told the user, if the bound ran
    /// out first: the delivery that follows would otherwise replace the notice on the overlay.
    pub fn take_release_note(&mut self) -> Option<String> {
        self.release_note.take()
    }

    /// The name of the capture that just ended, under which its recordings are kept.
    pub fn take_dictation(&mut self) -> Option<Dictation> {
        self.dictation.take()
    }

    /// Whether the speech server cut a transcript short in the capture that just ended.
    pub fn take_length_stop(&mut self) -> bool {
        std::mem::take(&mut self.length_stop) == LengthStop::Yes
    }

    /// Copies what the recognizer reports beside a final: its language and cut-short mark.
    fn note_final_details<S: RecognizerSession>(&mut self, session: &S) {
        if let Some(language) = session.language() {
            self.language = Some(language);
        }
        if session.length_stop() {
            self.length_stop = LengthStop::Yes;
        }
    }

    /// The presses refused during the capture that just ran, since this was last called: each
    /// was already told through the notice and the metrics.
    pub fn take_ignored(&mut self) -> Vec<Refusal> {
        std::mem::take(&mut self.ignored)
    }

    /// Writes the recordings still queued; call once at shutdown.
    pub async fn finish(mut self) {
        while self.ending_cues.join_next().await.is_some() {}
        self.recorder.finish().await;
    }

    /// Prepares a new cue output; call once a lost microphone is back, as both can be lost together.
    pub fn renew_cues(&self) {
        self.cues.renew();
    }

    /// The unhandled presses of a listener, also after it has stopped with an error. Unlike
    /// [`stop_listening`](Self::stop_listening) this does not skip presses of a listener that has
    /// not started.
    pub fn unhandled_presses(&self) -> Presses {
        self.key.clone()
    }

    /// Ends listening and hands its unhandled presses to the caller. The next listener ignores
    /// an already-held key.
    pub fn stop_listening(&mut self) -> Presses {
        let mut presses = self.key.clone();
        if self.listening == ListenState::Stopped {
            presses.skip();
        }
        self.listening = ListenState::Stopped;
        presses
    }

    /// Resumes after the caller has accounted for presses while the microphone was closed.
    pub fn resume_listening(&mut self, presses: Presses) {
        self.key = presses;
        self.listening = ListenState::Active;
    }

    fn set_state(&self, next: &EngineState) {
        publish_state(&self.state, self.status.as_ref(), next);
    }

    fn publish(&self, live: &Live<R::Session>) {
        if let Some(state) = live.waiting() {
            self.set_state(&state);
            return;
        }
        self.set_state(&match live.text.pending() {
            Some(pending) => EngineState::PendingEnding {
                route: pending.route,
                // What a submit shows is what its preview confirms.
                text: live
                    .submit_preview
                    .as_ref()
                    .map_or(pending.text.as_str(), |live| live.preview.text())
                    .to_owned(),
                waiting_for_quiet: pending.window == QuietWindow::WaitingForQuiet,
                preview: live
                    .submit_preview
                    .as_ref()
                    .map(|live| live.preview.clone()),
            },
            None => EngineState::Capturing {
                committed: live.text.text(),
                partial: live
                    .partial
                    .as_deref()
                    .map(|text| live::newest(text).to_owned()),
                notice: live.notice.clone().or_else(|| {
                    (live.hold_route == Some(CaptureRoute::Control))
                        .then(|| "Listening for a command".to_owned())
                }),
            },
        });
    }
}

#[cfg(test)]
mod tests {
    use super::live::{Done, Ready};
    use super::*;
    use crate::capture::CaptureRequest;
    use crate::engine::fakes::{FakeCuePlayer, FakeFrames, FakeWake, FrameFeed};
    use crate::hold::{Action, HoldInput, KeyBind, KeyMode, KeyName, KeyState};
    use crate::recognizer::{FakeControl, FakeRecognizer};
    use futures_util::future::FutureExt;

    fn hotkey_engine(
        status: Box<dyn Fn(Feedback<'_>)>,
    ) -> (
        Engine<FakeRecognizer, FakeWake, FakeCuePlayer>,
        FakeFrames,
        FrameFeed,
        HoldInput,
        FakeControl,
    ) {
        let gate = InputGate::default();
        let (frames, feed) = FakeFrames::new(&gate);
        let (wake, _) = FakeWake::new();
        let (cues, _) = FakeCuePlayer::new();
        let (recognizer, server) = FakeRecognizer::new();
        let (keys, hold) = HoldInput::new();
        let (engine, _) = Engine::new(
            Parts {
                recognizer,
                wake,
                cues,
                gate,
                http: ProviderClient::new().unwrap(),
                chat: None,
                hold,
                notice: Box::new(|_| {}),
                status,
            },
            &DesktopConfig::from_json_str("{}").unwrap(),
            Recorder::disabled(),
        );
        (engine, frames, feed, keys, server)
    }

    #[tokio::test(start_paused = true)]
    async fn key_presses_during_wake_dictation_are_refused_and_drained() {
        let refused = Rc::new(std::cell::RefCell::new(Vec::new()));
        let seen = Rc::clone(&refused);
        let (mut engine, mut frames, _feed, keys, mut server) =
            hotkey_engine(Box::new(move |feedback| {
                if let Feedback::KeyRefused(refusal) = feedback {
                    seen.borrow_mut().push(refusal);
                }
            }));
        let woke = Woke {
            at: Instant::now(),
            dictation: engine.recorder.begin(),
        };
        server.ready();
        let Ok(Ready { mut live, .. }) = engine.start(&mut frames, &woke, None).await else {
            panic!("the recognizer is ready");
        };

        engine.ignore_lost();
        assert!(
            refused.borrow().is_empty(),
            "an empty press cursor announced a refusal"
        );
        assert!(engine.take_ignored().is_empty(), "no press was lost");

        keys.set(true);
        keys.set(false);
        keys.set_write(true);
        // A press left in the cursor would keep the biased key branch ready on every loop.
        assert!(engine.on_key(&mut live, None, &mut frames).await.is_none());
        assert_eq!(engine.take_ignored(), [Refusal::Capturing]);
        assert!(
            engine.key.changed().now_or_never().is_none(),
            "both presses were drained"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_busy_start_shows_its_notice_until_words_arrive_and_does_not_restart_finishing() {
        let releases = Rc::new(std::cell::Cell::new(0));
        let feedback_count = Rc::clone(&releases);
        let (mut engine, mut frames, _feed, keys, mut server) =
            hotkey_engine(Box::new(move |feedback| {
                if matches!(feedback, Feedback::StreamingHoldReleased) {
                    feedback_count.set(feedback_count.get() + 1);
                }
            }));
        keys.set(true);
        let press = engine.key.take().expect("the Hold press");
        engine.begin_capture(press);
        let held = engine.held.take().expect("the Hold opened");
        let woke = engine.woke.take().expect("the Hold woke the engine");
        server.ready();
        let Ok(Ready { mut live, .. }) = engine.start(&mut frames, &woke, Some(&held)).await else {
            panic!("the recognizer is ready");
        };

        let start = KeyBind::new(Action::Write, KeyMode::Start, KeyName::f10());
        keys.key(0, &start, true);
        assert!(
            engine
                .on_key(&mut live, Some(&held), &mut frames)
                .await
                .is_none()
        );
        assert!(matches!(
            &*engine.state.borrow(),
            EngineState::Capturing { notice: Some(notice), .. }
                if notice == Refusal::Capturing.notice()
        ));
        assert_eq!(engine.take_ignored(), [Refusal::Capturing]);
        engine.on_partial(&mut live, "Hello".to_owned());

        tokio::time::advance(MIN_HOLD).await;
        keys.set(false);
        assert!(
            engine
                .on_key(&mut live, Some(&held), &mut frames)
                .await
                .is_none()
        );
        assert_eq!(server.input_ended_calls(), 1);
        assert_eq!(releases.get(), 1);
        let finishing = engine.state.borrow().clone();

        let stop = KeyBind::new(Action::Dictate, KeyMode::Stop, KeyName::f9());
        keys.key(0, &start, false);
        for (row, bind) in [(0, &start), (1, &stop)] {
            keys.key(row, bind, true);
            assert!(
                engine
                    .on_key(&mut live, Some(&held), &mut frames)
                    .await
                    .is_none()
            );
            assert_eq!(engine.take_ignored(), [Refusal::Capturing]);
            assert_eq!(*engine.state.borrow(), finishing);
            assert_eq!(server.input_ended_calls(), 1);
            assert_eq!(releases.get(), 1);
        }
        assert!(matches!(
            engine.on_tail(&mut live, Some(&held)),
            Some(Done::Accepted(CaptureRequest { route: CaptureRoute::Paste, text }))
                if text == "Hello"
        ));
    }

    #[tokio::test]
    async fn dictation_wakes_when_its_score_crosses() {
        let config = DesktopConfig::from_json_str("{}").expect("default config");
        let gate = InputGate::default();
        let (mut frames, feed) = FakeFrames::new(&gate);
        let (wake, control) = FakeWake::new();
        control.score_and_detect(0.8, config.wake.capture().threshold.get());
        let (recognizer, _) = FakeRecognizer::new();
        let (cues, _) = FakeCuePlayer::new();
        let (_hold_tx, hold) = watch::channel(KeyState::default());
        let (mut engine, _) = Engine::new(
            Parts {
                recognizer,
                wake,
                cues,
                gate,
                http: ProviderClient::new().unwrap(),
                chat: None,
                hold,
                notice: Box::new(|_| {}),
                status: Box::new(|_| {}),
            },
            &config,
            Recorder::disabled(),
        );
        feed.send([2_000; FRAME_SAMPLES]);
        drop(feed);

        let heard = tokio::time::timeout(Duration::from_secs(10), engine.listen(&mut frames))
            .await
            .expect("the queued frame is scored even while the hold key is idle");
        assert!(matches!(heard, Ok(WakeTrigger::Capture)));
        let outcome =
            tokio::time::timeout(Duration::from_secs(10), engine.capture(&mut frames, None))
                .await
                .expect("the closed microphone ends the capture even though no input stays quiet");
        assert!(
            matches!(
                outcome,
                Captured::Settled(Settled {
                    outcome: CaptureOutcome::Failed { .. },
                    ..
                })
            ),
            "the closed microphone failed the capture"
        );
    }

    #[test]
    fn not_ready_names_what_waited_and_the_setting_to_fix() {
        let cases = [
            (
                SpeechSource::direct("Office", "ws://127.0.0.1:9".to_owned()),
                "The speech server \"Office\" at ws://127.0.0.1:9 was not ready after 8 seconds. Nothing was delivered. Check that it is running, or fix its address under Settings → Providers.",
            ),
            (
                SpeechSource::on_device("On this computer", "nemotron_160ms".to_owned()),
                "The speech model \"On this computer\" (nemotron_160ms) was not ready after 8 seconds. Nothing was delivered. Wait for it to finish loading, or pick another under Settings → Speech & spelling.",
            ),
        ];
        for (speech, expected) in cases {
            let error = CaptureError::NotReady {
                waited: READY_TIMEOUT,
                speech,
            };
            assert_eq!(error.to_string(), expected);
        }
    }
}

#[cfg(test)]
mod chat_tests;
