//! Runs the capture engine on its own thread and follows the app's control messages.

use std::cell::RefCell;
use std::future::Future;
use std::path::PathBuf;
use std::pin::pin;
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;
#[cfg(test)]
use serde_json::json;
use thalvi_desktop::audio::{Frames, InputGate, Microphone};
use thalvi_desktop::capture::{CaptureRoute, EndingPauses};
use thalvi_desktop::chosen::{Chosen, Preload};
use thalvi_desktop::config::DesktopConfig;
use thalvi_desktop::delivery::{Bound, Delivery, Finished};
use thalvi_desktop::device::Step;
use thalvi_desktop::draft::{Draft, Drafts};
use thalvi_desktop::engine::{
    CaptureError, CaptureOutcome, CpalCuePlayer, CuePlayer, Engine, EngineHandle, EngineState,
    Feedback, FrameSource, Parts, WakeDetector, WakeTrigger,
};
use thalvi_desktop::entries::LiveKind;
use thalvi_desktop::feed::{Clip, Fed, Feed, FeedEnd, Feeder};
use thalvi_desktop::history::{Capture, Store as History};
use thalvi_desktop::hold::{HoldInput, KeyState, Presses, Refusal};
use thalvi_desktop::host::{
    Desktop, HoldReport, Host, HostError, StatusAnnouncer, WindowApp, status_announcer,
};
use thalvi_desktop::learn::{FieldLimit, FieldProbe, Learning, watch};
use thalvi_desktop::metrics::{Event, Metrics, Recorder};
use thalvi_desktop::models::{ListedSpeech, ModelStore};
use thalvi_desktop::recognizer::{Recognizer, RecognizerError};
use thalvi_desktop::report::{UserError, causes};
use thalvi_desktop::speech_device::SpeechDevices;
use thalvi_desktop::wake::{WakeConfig, WakeEngine};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::{JoinHandle, LocalSet};

use crate::announcement::Announcements;
use crate::status::{
    Failure, FailureKind, LighterModel, Mode, STARTING_NOTICE, Status, View, WAKE_DOWNLOAD_NOTICE,
    load_notice,
};
use crate::update::Stop;

/// How long a quit waits for the engine to close the microphone and the recognizer.
pub(crate) const QUIT_TIMEOUT: Duration = Duration::from_secs(5);

/// Starts or stops the field listener when the learning switch changes.
pub(crate) type LearnFields = Arc<dyn Fn(bool) -> Result<(), FieldLimit> + Send + Sync>;

/// Sets the host's paste-keys switch when it changes; `Unsupported` desktops are ignored here.
pub(crate) type SetPasteKeys = Arc<dyn Fn(bool) -> Result<(), HostError> + Send + Sync>;

/// The host calls the runner makes as a switch changes, passed to the engine as one argument.
pub(crate) struct HostSwitches {
    pub(crate) learn_fields: LearnFields,
    pub(crate) paste_keys: SetPasteKeys,
}

/// What the app asks of the engine.
#[derive(Debug)]
pub enum Control {
    /// Off closes the microphone; on opens it again.
    SetListening(bool),
    /// Toggle the runner-owned listening intent, including while starting.
    ToggleListening,
    /// Cancels the capture in progress, and stops a file being fed.
    Cancel,
    /// Plays a file's audio in place of the microphone's.
    Feed(Feed),
    /// Takes new settings in between captures.
    Apply(Box<DesktopConfig>),
    /// The desktop refused to report the hold key; the notice says so in plain words.
    HoldKeyFailed(String),
    /// The desktop can report the hold keys again.
    HoldKeyWorks,
    /// The status overlay failed, or recovered (`None`). Shown while nothing else has failed.
    Overlay(Option<Failure>),
    /// Stops for an update, but only if nothing is going on.
    RestartIfIdle(Restart),
    /// A download of this catalog model finished; load it if the active entry uses it and it is not loaded.
    ReloadSpeechModel(ListedSpeech),
    /// Stops the local chat child and removes its model between captures.
    RemoveChat(oneshot::Sender<Result<(), String>>),
    /// Takes the lighter-model offer off a failure without hiding the failure itself.
    DismissError,
    /// A tray switch to the lighter model failed; says why and keeps the offer.
    OfferFailed(String),
    /// Cancels any capture, closes the microphone and the recognizer, and stops.
    Quit,
}

/// A request to stop for an update: `prepare` saves what the next start needs, given whether
/// listening is paused, and runs only once the engine has found itself idle.
pub struct Restart {
    prepare: Box<dyn FnOnce(bool) -> Result<(), String> + Send>,
    reply: oneshot::Sender<Stop>,
}

impl Restart {
    pub fn new(
        prepare: impl FnOnce(bool) -> Result<(), String> + Send + 'static,
        reply: oneshot::Sender<Stop>,
    ) -> Self {
        Self {
            prepare: Box::new(prepare),
            reply,
        }
    }
}

impl std::fmt::Debug for Restart {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Restart")
    }
}

/// The saved microphone choice, the device actually open, and whether listening is paused.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioStatus {
    /// The device named in the saved config; `None` follows the system default.
    pub selected: Option<String>,
    /// The name of the device the opened stream uses; `None` when no stream is open.
    pub active: Option<String>,
    pub paused: bool,
    /// Why the selected device could not be opened while `active` stays open; `None` otherwise.
    pub problem: Option<String>,
}

/// The in-memory stores the engine and the commands share.
pub(crate) struct StoreHandles {
    pub(crate) history: Arc<History>,
    pub(crate) drafts: Arc<Drafts>,
    pub(crate) learning: Arc<Learning>,
}

/// The app's side of the engine thread.
pub struct EngineLink {
    control: mpsc::UnboundedSender<Control>,
    /// Set on quit, so an engine build stops at once while other controls wait in order.
    quitting: watch::Sender<bool>,
    publisher: Arc<Publisher>,
    status: watch::Receiver<Status>,
    level: watch::Receiver<f32>,
    audio: watch::Receiver<AudioStatus>,
    feeding: watch::Receiver<bool>,
    stopped: Mutex<std_mpsc::Receiver<()>>,
    key: HoldInput,
    pub last_writing_window: Arc<Mutex<Option<WindowApp>>>,
}

impl EngineLink {
    /// Starts the engine thread; it loads the wake word models before it listens. Listening starts
    /// `paused` when the user had paused it before an update restarted the app.
    ///
    /// # Errors
    /// Fails when the thread or its runtime cannot start.
    pub fn start(
        config: DesktopConfig,
        delivery: Arc<Delivery<Desktop>>,
        stores: StoreHandles,
        devices: Arc<SpeechDevices>,
        paused: bool,
        whisper_helpers: PathBuf,
        switches: HostSwitches,
    ) -> Result<Self, String> {
        let (link, ends, stopped) = Self::wire_with(
            &config,
            paused,
            status_announcer(),
            Arc::clone(&stores.learning),
            switches,
        );
        let (ready_tx, ready) = std_mpsc::channel();
        std::thread::Builder::new()
            .name("thalvi-engine".to_owned())
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|error| format!("Thalvi could not start: {error}"));
                let runtime = match runtime {
                    Ok(runtime) => runtime,
                    Err(message) => {
                        let _ = ready_tx.send(Err(message));
                        return;
                    }
                };
                let _ = ready_tx.send(Ok(()));
                let rig = DesktopRig {
                    http: reqwest::Client::new(),
                    devices,
                    whisper_helpers,
                };
                LocalSet::new().block_on(
                    &runtime,
                    ends.run(config, paused, rig, delivery, stores.history, stores.drafts),
                );
                finish_runtime(runtime, &stopped);
            })
            .map_err(|error| format!("Thalvi could not start: {error}"))?;
        ready
            .recv()
            .map_err(|_| "Thalvi could not start the engine.".to_owned())??;
        Ok(link)
    }

    #[cfg(test)]
    fn wire(config: &DesktopConfig, paused: bool) -> (Self, RunnerEnds, std_mpsc::Sender<()>) {
        Self::wire_with(
            config,
            paused,
            None,
            Arc::new(Learning::default()),
            HostSwitches {
                learn_fields: Arc::new(|_| Ok(())),
                paste_keys: Arc::new(|_| Ok(())),
            },
        )
    }

    fn wire_with(
        config: &DesktopConfig,
        paused: bool,
        announcer: Option<Arc<dyn StatusAnnouncer>>,
        learning: Arc<Learning>,
        switches: HostSwitches,
    ) -> (Self, RunnerEnds, std_mpsc::Sender<()>) {
        let last_writing_window = Arc::new(Mutex::new(None));
        let (control, control_rx) = mpsc::unbounded_channel();
        let (status_tx, status) = watch::channel(Status::Loading {
            notice: STARTING_NOTICE.to_owned(),
            downloading: false,
        });
        let publisher = Publisher::announcing(status_tx, config.ending_pause, announcer);
        publisher.update(|view| view.wake_words = config.wake.enabled());
        let (level_tx, level) = watch::channel(0.0);
        let (audio_tx, audio) = watch::channel(AudioStatus {
            selected: config.microphone.clone(),
            active: None,
            paused,
            problem: None,
        });
        let (feeding_tx, feeding) = watch::channel(false);
        let (watch_enabled, watch_enabled_rx) = watch::channel(config.stt.learn_from_corrections);
        let (quitting, quitting_rx) = watch::channel(false);
        let (key, key_state) = HoldInput::new();
        let (stopped_tx, stopped) = std_mpsc::channel();
        let link = Self {
            control,
            quitting,
            publisher: Arc::clone(&publisher),
            status,
            level,
            audio,
            feeding,
            stopped: Mutex::new(stopped),
            key,
            last_writing_window: Arc::clone(&last_writing_window),
        };
        let ends = RunnerEnds {
            control: control_rx,
            publisher,
            level: Arc::new(level_tx),
            audio: audio_tx,
            feeding: Arc::new(feeding_tx),
            key: key_state,
            quitting: quitting_rx,
            last_writing_window,
            learning,
            watch_enabled,
            watch_enabled_rx,
            learn_fields: switches.learn_fields,
            paste_keys: switches.paste_keys,
        };
        (link, ends, stopped_tx)
    }

    /// Marks that a saved settings change requiring an engine rebuild is on its way, so every
    /// status reader sees Loading before the runner even receives `Control::Apply`.
    pub fn begin_rebuild(&self) {
        self.publisher.queue_rebuild();
    }

    /// Whether a settings change that rebuilds the engine is queued or running, so the next
    /// dictation uses models that are still to load, even while a capture runs on the old ones.
    #[must_use]
    pub fn rebuilding_updates(&self) -> watch::Receiver<bool> {
        self.publisher.rebuilding.subscribe()
    }

    /// Where the hold key's presses and releases come in.
    #[must_use]
    pub fn hold_input(&self) -> HoldInput {
        self.key.clone()
    }

    pub fn send(&self, control: Control) {
        // The engine thread is gone only while the app quits or after it failed.
        let _ = self.control.send(control);
    }

    /// Tells the user about a hold key problem found after the keys were set up, such as binds
    /// Hyprland dropped.
    pub fn hold_problems(&self) -> impl Fn(HoldReport) + Send + Sync + 'static {
        let control = self.control.clone();
        move |notice| {
            let _ = control.send(match notice {
                HoldReport::Problem(notice) => Control::HoldKeyFailed(notice),
                HoldReport::Working => Control::HoldKeyWorks,
            });
        }
    }

    #[must_use]
    pub fn status(&self) -> Status {
        self.status.borrow().clone()
    }

    #[must_use]
    pub fn status_updates(&self) -> watch::Receiver<Status> {
        self.status.clone()
    }

    #[must_use]
    pub fn level_updates(&self) -> watch::Receiver<f32> {
        self.level.clone()
    }

    #[must_use]
    pub fn audio(&self) -> AudioStatus {
        self.audio.borrow().clone()
    }

    #[must_use]
    pub fn audio_updates(&self) -> watch::Receiver<AudioStatus> {
        self.audio.clone()
    }

    /// Whether a file's audio is being fed in place of the microphone's.
    #[must_use]
    pub fn feeding_updates(&self) -> watch::Receiver<bool> {
        self.feeding.clone()
    }

    /// Feeds `clip` in place of the microphone and says how it went, once it has.
    pub async fn feed(&self, clip: Clip) -> FeedEnd {
        let (feed, ended) = Feed::new(clip);
        self.send(Control::Feed(feed));
        // The engine is gone only while the app quits or after it failed.
        ended.await.unwrap_or(FeedEnd::Cancelled)
    }

    /// Stops the engine and waits until the microphone and the recognizer are closed.
    ///
    /// Blocks for at most a few seconds.
    pub fn quit(&self) {
        self.stop();
        self.wait_stopped();
    }

    /// Tells the engine to stop, without waiting for it.
    fn stop(&self) {
        self.quitting.send_replace(true);
        self.send(Control::Quit);
    }

    /// Waits until the engine has closed the microphone and the recognizer, for at most a few seconds.
    pub fn wait_stopped(&self) {
        let stopped = self.stopped.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = stopped.recv_timeout(QUIT_TIMEOUT);
    }
}

struct RunnerEnds {
    control: mpsc::UnboundedReceiver<Control>,
    publisher: Arc<Publisher>,
    level: Arc<watch::Sender<f32>>,
    audio: watch::Sender<AudioStatus>,
    feeding: Arc<watch::Sender<bool>>,
    key: watch::Receiver<KeyState>,
    quitting: watch::Receiver<bool>,
    last_writing_window: Arc<Mutex<Option<WindowApp>>>,
    learning: Arc<Learning>,
    watch_enabled: watch::Sender<bool>,
    watch_enabled_rx: watch::Receiver<bool>,
    learn_fields: LearnFields,
    paste_keys: SetPasteKeys,
}

impl RunnerEnds {
    async fn run<S: Rig>(
        self,
        config: DesktopConfig,
        paused: bool,
        rig: S,
        delivery: Arc<Delivery<S::Host>>,
        history: Arc<History>,
        drafts: Arc<Drafts>,
    ) {
        let _watch_guard = self.watch_enabled_rx;
        Runner::new(
            config,
            delivery,
            self.control,
            self.publisher,
            self.level,
            self.audio,
            Shared {
                rig,
                key: self.key,
                quitting: self.quitting,
                history,
                drafts,
                feeding: self.feeding,
                paused,
                last_writing_window: self.last_writing_window,
                learning: self.learning,
                watch_enabled: self.watch_enabled,
                learn_fields: self.learn_fields,
                paste_keys: self.paste_keys,
            },
        )
        .run()
        .await;
    }
}

/// Finishes background writes before letting the app exit.
fn finish_runtime(runtime: tokio::runtime::Runtime, stopped: &std_mpsc::Sender<()>) {
    drop(runtime);
    let _ = stopped.send(());
}

/// Loads the wake models, with the status saying so while a file downloads.
async fn load_wake<T>(
    publisher: &Publisher,
    config: &WakeConfig,
    store: &ModelStore,
    load: impl Future<Output = T>,
) -> T {
    let downloads = WakeEngine::needs_download(config, store).await;
    if !downloads {
        println!("Loading the wake word models.");
        return load.await;
    }
    println!("{WAKE_DOWNLOAD_NOTICE}");
    publisher.mode(Mode::WakeDownload);
    let loaded = load.await;
    publisher.mode(Mode::Starting);
    loaded
}

struct PublisherState {
    view: View,
    announced_finishing: bool,
    /// Incremented each time a saved settings change requiring a rebuild is queued for the runner.
    requested_apply: u64,
    /// Latest `requested_apply` whose `Runner::apply` has completed (including `resume_listening`).
    completed_apply: u64,
    /// True while `Runner::apply` is executing a rebuild.
    applying: bool,
}

impl PublisherState {
    fn sync_rebuilding(&mut self) {
        self.view.rebuilding = self.applying || self.completed_apply < self.requested_apply;
    }
}

/// Derives the status from the view and publishes it when it changes.
pub(crate) struct Publisher {
    state: Mutex<PublisherState>,
    out: watch::Sender<Status>,
    /// Whether a rebuild is queued or running: the next dictation waits for models still to load.
    rebuilding: watch::Sender<bool>,
    /// The failure the last speech model load showed, so a reload clears that and no other.
    load_failure: Mutex<Option<Failure>>,
    /// What each published status change says to a screen reader.
    announcements: Announcements,
}

impl Publisher {
    #[cfg(test)]
    fn new(out: watch::Sender<Status>, pauses: EndingPauses) -> Arc<Self> {
        Self::announcing(out, pauses, None)
    }

    fn announcing(
        out: watch::Sender<Status>,
        pauses: EndingPauses,
        announcer: Option<Arc<dyn StatusAnnouncer>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(PublisherState {
                view: View {
                    // The models load before the first capture can start.
                    mode: Mode::Starting,
                    engine: EngineState::Listening,
                    target: None,
                    copies: false,
                    pauses,
                    loading: None,
                    wake_words: true,
                    rebuilding: false,
                    offer: None,
                },
                requested_apply: 0,
                completed_apply: 0,
                applying: false,
                announced_finishing: false,
            }),
            out,
            rebuilding: watch::channel(false).0,
            load_failure: Mutex::new(None),
            announcements: Announcements::new(announcer),
        })
    }

    fn mutate<R>(&self, change: impl FnOnce(&mut PublisherState) -> R) -> R {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let result = change(&mut state);
        state.sync_rebuilding();
        let status = state.view.status();
        self.rebuilding.send_if_modified(|current| {
            let changed = *current != state.view.rebuilding;
            *current = state.view.rebuilding;
            changed
        });
        let finishing = matches!(
            status,
            Status::Finishing { .. } | Status::Transcribing { .. }
        );
        let mut spoken = None;
        self.out.send_if_modified(|current| {
            if *current == status {
                return false;
            }
            if !finishing || !state.announced_finishing {
                spoken = self.announcements.for_change(current, &status);
            }
            *current = status;
            true
        });
        if let Some((announcer, words)) = spoken {
            if finishing {
                state.announced_finishing = true;
            }
            announcer.announce(&words);
        }
        result
    }

    fn update(&self, change: impl FnOnce(&mut View)) {
        self.mutate(|state| change(&mut state.view));
    }

    fn queue_rebuild(&self) {
        self.mutate(|state| {
            state.requested_apply += 1;
        });
    }

    fn start_apply(&self) -> u64 {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.requested_apply
    }

    fn set_applying(&self, applying: bool) {
        self.mutate(|state| {
            state.applying = applying;
        });
    }

    fn finish_apply(&self, seq: u64) {
        self.mutate(|state| {
            state.completed_apply = state.completed_apply.max(seq);
            state.applying = false;
        });
    }

    fn failed(&self) -> bool {
        matches!(
            self.state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .view
                .mode,
            Mode::Failed(_)
        )
    }

    /// Whether the status shows an overlay failure, which recovery may clear.
    fn overlay_failed(&self) -> bool {
        matches!(
            &self
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .view
                .mode,
            Mode::Failed(failure) if failure.headline == "Status overlay unavailable"
        )
    }

    fn hold_failed(&self) -> bool {
        matches!(
            &self
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .view
                .mode,
            Mode::Failed(failure) if failure.headline == "Hold key unavailable"
        )
    }

    fn mode(&self, mode: Mode) {
        self.update(|view| {
            view.mode = mode;
            view.offer = None;
        });
    }

    /// Shows `mode`, offering `lighter` while it is the failure that suggests another model.
    fn mode_with(&self, mode: Mode, lighter: Option<LighterModel>) {
        self.update(|view| {
            view.mode = mode;
            view.offer = lighter;
        });
    }

    /// Takes the offer off the failure, which stays until the next capture starts.
    fn dismiss_offer(&self) {
        self.update(|view| view.offer = None);
    }

    /// The lighter model a failure currently offers.
    fn offer(&self) -> Option<LighterModel> {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .view
            .offer
    }

    /// Shows the opened microphone listening, or the speech model load failure while the model is still not loaded.
    fn microphone_opened(&self, model_unloaded: bool) {
        let load_failure = model_unloaded
            .then(|| {
                self.load_failure
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone()
            })
            .flatten();
        self.mode(load_failure.map_or(Mode::Idle, Mode::Failed));
    }

    /// Takes the speech model load failure off the status, if it still shows it, so the next load shows its progress.
    fn load_started(&self) {
        let Some(failure) = self
            .load_failure
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        else {
            return;
        };
        self.update(|view| {
            if view.mode == Mode::Failed(failure) {
                view.mode = Mode::Idle;
            }
        });
    }

    /// A capture started at the wake: in `window` when one was bound, on a desktop that `copies`
    /// the text to the clipboard or pastes it.
    fn woke(&self, window: Option<String>, copies: bool) {
        self.update(|view| {
            view.copies = copies;
            // The clipboard is no window to name; the label and the notice say what happens.
            view.target = window.filter(|_| !copies);
        });
    }

    fn loading(&self, load: Option<Step>) {
        self.update(|view| view.loading = load);
    }

    /// Says why a press of the hold key started nothing. A refusal that only repeats an earlier
    /// failure does not hide it, and followers hear of it even when the status is unchanged, so
    /// an overlay that has hidden the failure shows it again.
    fn refused(&self, refusal: Refusal) {
        if refusal == Refusal::Paused || !self.failed() {
            self.mode(Mode::Failed(Failure {
                kind: FailureKind::Other,
                notice: refusal.notice().to_owned(),
                headline: refusal.headline().to_owned(),
                causes: Vec::new(),
            }));
        }
        self.out.send_modify(|_| {});
    }

    #[cfg(test)]
    fn view(&self) -> View {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .view
            .clone()
    }

    fn notice_sink(self: &Arc<Self>) -> Box<dyn Fn(&str)> {
        let publisher = Arc::clone(self);
        Box::new(move |notice| {
            println!("{notice}");
            if !publisher.failed() {
                publisher.mode(Mode::Failed(Failure {
                    kind: FailureKind::Other,
                    notice: notice.to_owned(),
                    headline: "Dictation notice".to_owned(),
                    causes: Vec::new(),
                }));
            }
        })
    }

    /// Publishes each state and release in order, even if a watch would skip it.
    fn status_sink(self: &Arc<Self>) -> Box<dyn Fn(Feedback<'_>)> {
        let publisher = Arc::clone(self);
        Box::new(move |feedback| match feedback {
            Feedback::State(engine) => publisher.mutate(|state| {
                if matches!(engine, EngineState::StartingCapture) {
                    state.announced_finishing = false;
                }
                state.view.engine = engine.clone();
            }),
            Feedback::KeyRefused(refusal) => publisher.refused(refusal),
            Feedback::StreamingHoldReleased => {
                let mut state = publisher
                    .state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if !state.announced_finishing {
                    state.announced_finishing = true;
                    publisher.announcements.finishing();
                }
            }
        })
    }
}

/// Loads the model, showing each step it takes until it is ready, and a failure as a notice.
async fn load_showing(local: &(impl Preload + ?Sized), publisher: &Publisher) {
    let mut steps = local.steps();
    let load = local.load();
    tokio::pin!(load);
    let loaded = loop {
        tokio::select! {
            loaded = &mut load => break loaded,
            Ok(()) = steps.changed() => {
                let step = *steps.borrow_and_update();
                println!("{}", load_notice(step));
                publisher.loading(Some(step));
            }
        }
    };
    if let Err(error) = &loaded {
        println!("{error}");
    }
    let failure = loaded.err().map(|error| Failure {
        kind: FailureKind::Recognizer,
        notice: format!("{error} Dictation will try again when you start it."),
        headline: error.headline(),
        causes: causes(&error),
    });
    publisher
        .load_failure
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone_from(&failure);
    publisher.update(|view| {
        view.loading = None;
        if let Some(failure) = failure
            && !matches!(view.mode, Mode::Paused | Mode::Delivering(_))
        {
            view.mode = Mode::Failed(failure);
            view.offer = None;
        }
    });
}

/// Whether a finished download calls for loading the model again: it is the one in use and not loaded.
fn reload_wanted<P: Preload + ?Sized>(uses_downloaded: bool, local: Option<&P>) -> bool {
    uses_downloaded && local.is_some_and(|local| local.device().is_none())
}

pub(crate) trait Rig: Sized {
    type Recognizer: Recognizer + 'static;
    type Wake: WakeDetector;
    type Cues: CuePlayer + 'static;
    type Input: Input;
    type Host: Host + 'static;

    async fn load(
        &self,
        config: &DesktopConfig,
        gate: &InputGate,
        publisher: &Arc<Publisher>,
    ) -> Result<Loaded<Self>, Failure>;
    fn input(&self, gate: InputGate, device: Option<String>, metrics: Metrics) -> Self::Input;
}

pub(crate) trait Input: Sized {
    type Frames: FrameSource;

    fn active_name(&self) -> Option<&str>;
    fn select(&mut self, device: Option<String>);
    fn pause(&mut self);
    async fn open(self) -> Result<(Self, Result<Self::Frames, Failure>), Failure>;
    async fn replace(self) -> Result<(Self, Result<Self::Frames, Failure>), Failure>;
}

impl Input for Microphone {
    type Frames = Frames;

    fn active_name(&self) -> Option<&str> {
        self.active_name()
    }

    fn select(&mut self, device: Option<String>) {
        self.select(device);
    }

    fn pause(&mut self) {
        self.pause();
    }

    async fn open(mut self) -> Result<(Self, Result<Frames, Failure>), Failure> {
        let (microphone, frames) = tokio::task::spawn_blocking(move || {
            let frames = Microphone::open(&mut self);
            (self, frames)
        })
        .await
        .map_err(|error| audio_thread_crashed(&error))?;
        Ok((microphone, frames.map_err(|error| Failure::of(&error))))
    }

    async fn replace(mut self) -> Result<(Self, Result<Frames, Failure>), Failure> {
        let (microphone, frames) = tokio::task::spawn_blocking(move || {
            let frames = Microphone::replace(&mut self);
            (self, frames)
        })
        .await
        .map_err(|error| audio_thread_crashed(&error))?;
        Ok((microphone, frames.map_err(|error| Failure::of(&error))))
    }
}

pub(crate) struct Loaded<S: Rig> {
    recognizer: S::Recognizer,
    wake: S::Wake,
    cues: S::Cues,
    recorder: Recorder,
    http: reqwest::Client,
    chat: Option<thalvi_desktop::chat::Chat>,
    local: Option<Arc<dyn Preload>>,
}

struct DesktopRig {
    http: reqwest::Client,
    devices: Arc<SpeechDevices>,
    whisper_helpers: PathBuf,
}

impl Rig for DesktopRig {
    type Recognizer = Chosen;
    type Wake = WakeEngine;
    type Cues = CpalCuePlayer;
    type Input = Microphone;
    type Host = Desktop;

    async fn load(
        &self,
        config: &DesktopConfig,
        gate: &InputGate,
        publisher: &Arc<Publisher>,
    ) -> Result<Loaded<Self>, Failure> {
        let recorder =
            Recorder::per_user(config.recordings).map_err(|error| Failure::of(&error))?;
        let store = ModelStore::per_user().map_err(|error| Failure::of(&error))?;
        let started = Instant::now();
        let wake = load_wake(
            publisher,
            &config.wake,
            &store,
            WakeEngine::load(&config.wake, &store),
        )
        .await;
        recorder.metric(
            Event::WakeLoad,
            if wake.is_ok() { "ok" } else { "error" },
            Some(started.elapsed()),
            Value::Null,
        );
        let wake = wake.map_err(|error| Failure::of(&error))?;
        let metrics = recorder.metrics();
        let chosen = |entry, store| {
            Chosen::new(
                entry,
                store,
                self.http.clone(),
                metrics.clone(),
                &config.stt.phrases,
                self.devices.adapters(),
                &self.whisper_helpers,
            )
        };
        let chat = (config.writing.as_ref())
            .and_then(thalvi_desktop::writing::Writing::on_computer)
            .map(|requested| thalvi_desktop::chat::Chat::on_computer(store.clone(), requested));
        let recognizer = chosen(config.stt.entries.active_live(), store);
        let local = recognizer.local();
        self.devices.use_recognizer(local.clone());
        Ok(Loaded {
            recognizer,
            wake,
            cues: CpalCuePlayer::new(config.cues, gate.clone()),
            recorder,
            http: self.http.clone(),
            chat,
            local,
        })
    }

    fn input(&self, gate: InputGate, device: Option<String>, metrics: Metrics) -> Microphone {
        Microphone::new(gate, device, metrics)
    }
}

/// Everything one engine needs; replaced when settings change.
struct Session<S: Rig> {
    engine: Engine<S::Recognizer, S::Wake, S::Cues>,
    /// The local recognizer, whose model loads ahead of the first dictation.
    local: Option<Arc<dyn Preload>>,
    handle: EngineHandle,
    gate: InputGate,
    device: Option<String>,
    metrics: Metrics,
    microphone: Option<S::Input>,
    frames: Option<Fed<<S::Input as Input>::Frames>>,
    feeder: Feeder,
}

impl<S: Rig> Session<S> {
    fn active_device(&self) -> Option<String> {
        self.frames.as_ref()?;
        self.microphone
            .as_ref()
            .and_then(|microphone| microphone.active_name().map(str::to_owned))
    }

    fn close_microphone(&mut self) {
        self.engine.stop_listening();
        self.feeder.cancel();
        self.frames = None;
        if let Some(microphone) = &mut self.microphone {
            microphone.pause();
        }
    }

    async fn open_microphone(&mut self, rig: &S) -> Result<(), Failure> {
        let microphone = self.microphone.take().unwrap_or_else(|| {
            rig.input(self.gate.clone(), self.device.clone(), self.metrics.clone())
        });
        let (microphone, frames) = microphone.open().await?;
        self.microphone = Some(microphone);
        self.frames = Some(self.feeder.wrap(frames?));
        Ok(())
    }

    /// Selects `device` for every later open and, while the microphone is open, opens it beside the
    /// open one and swaps them once it works. A device that cannot be opened leaves the open one
    /// running.
    async fn switch_microphone(&mut self, device: Option<String>) -> Result<(), Failure> {
        self.device.clone_from(&device);
        let Some(mut microphone) = self.microphone.take() else {
            return Ok(());
        };
        microphone.select(device);
        if self.frames.is_none() {
            self.microphone = Some(microphone);
            return Ok(());
        }
        let (microphone, frames) = microphone.replace().await?;
        self.microphone = Some(microphone);
        let frames = frames?;
        let presses = self.engine.stop_listening();
        self.frames = Some(self.feeder.wrap(frames));
        self.engine.resume_listening(presses);
        Ok(())
    }

    /// Flushes the recordings and closes the microphone.
    async fn close(mut self) {
        self.close_microphone();
        self.engine.finish().await;
    }
}

fn audio_thread_crashed(error: &tokio::task::JoinError) -> Failure {
    Failure {
        kind: FailureKind::Other,
        notice: "The microphone's audio thread crashed. Restart Thalvi.".to_owned(),
        headline: "Microphone crashed — restart Thalvi".to_owned(),
        causes: vec![error.to_string()],
    }
}

enum Flow {
    Continue,
    Quit,
}

enum Woke {
    Trigger(Result<WakeTrigger, thalvi_desktop::engine::ListenError>),
    Control(Option<Control>),
    /// A file playing with no microphone has ended, before it woke a capture.
    FileEnded,
}

/// What the app shares with the runner besides its controls.
struct Shared<S: Rig> {
    rig: S,
    last_writing_window: Arc<Mutex<Option<WindowApp>>>,
    /// Whether the hold key is down.
    key: watch::Receiver<KeyState>,
    quitting: watch::Receiver<bool>,
    history: Arc<History>,
    drafts: Arc<Drafts>,
    /// Whether a file's audio is being fed in place of the microphone's.
    feeding: Arc<watch::Sender<bool>>,
    /// Whether listening starts paused.
    paused: bool,
    learning: Arc<Learning>,
    watch_enabled: watch::Sender<bool>,
    learn_fields: LearnFields,
    paste_keys: SetPasteKeys,
}

struct Runner<S: Rig> {
    config: DesktopConfig,
    session: Option<Session<S>>,
    paused: bool,
    stopping: bool,
    /// Set while listening wants a microphone it does not have: how many reopen attempts failed.
    reopen_failures: Option<u32>,
    /// Why the microphone could not be opened. Kept so a file played instead does not clear it.
    open_failure: Option<Failure>,
    /// Why the selected microphone could not be opened while another stays open.
    microphone_problem: Option<String>,
    /// Settings that arrived during a capture.
    pending: Option<DesktopConfig>,
    /// A refused hold key not yet shown.
    hold_problem: Option<String>,
    /// The app and title of the last window a capture was bound to. Settings offers it when it
    /// cannot read the window that was focused before it opened. The title never leaves this.
    last_writing_window: Arc<Mutex<Option<WindowApp>>>,
    control: mpsc::UnboundedReceiver<Control>,
    publisher: Arc<Publisher>,
    level: Arc<watch::Sender<f32>>,
    audio: watch::Sender<AudioStatus>,
    delivery: Arc<Delivery<S::Host>>,
    history: Arc<History>,
    drafts: Arc<Drafts>,
    feeding: Arc<watch::Sender<bool>>,
    rig: S,
    /// Loads the current engine's speech model.
    loading: Option<JoinHandle<()>>,
    /// The hold key, for presses the engine is not listening for.
    key: Presses,
    key_state: watch::Receiver<KeyState>,
    quitting: watch::Receiver<bool>,
    learning: Arc<Learning>,
    watch_enabled: watch::Sender<bool>,
    /// Starts and stops the field listener as the switch changes.
    learn_fields: LearnFields,
    /// Sets the host's paste-keys switch as it changes.
    paste_keys: SetPasteKeys,
    /// The listener's last requested state, so an unchanged setting does not restart it.
    field_listening: Option<bool>,
    /// The paste-keys switch's last requested state, so an unchanged setting does not re-set it.
    paste_keys_set: Option<bool>,
    /// Stops the field watch of the previous delivery when a newer one arrives.
    watch_cancel: Option<oneshot::Sender<()>>,
}

impl<S: Rig> Runner<S> {
    fn new(
        config: DesktopConfig,
        delivery: Arc<Delivery<S::Host>>,
        control: mpsc::UnboundedReceiver<Control>,
        publisher: Arc<Publisher>,
        level: Arc<watch::Sender<f32>>,
        audio: watch::Sender<AudioStatus>,
        shared: Shared<S>,
    ) -> Self {
        Self {
            config,
            session: None,
            paused: shared.paused,
            stopping: false,
            reopen_failures: None,
            open_failure: None,
            microphone_problem: None,
            pending: None,
            hold_problem: None,
            last_writing_window: shared.last_writing_window,
            control,
            publisher,
            level,
            audio,
            delivery,
            history: shared.history,
            drafts: shared.drafts,
            feeding: shared.feeding,
            rig: shared.rig,
            loading: None,
            key: Presses::new(shared.key.clone()),
            key_state: shared.key,
            quitting: shared.quitting,
            learning: shared.learning,
            watch_enabled: shared.watch_enabled,
            learn_fields: shared.learn_fields,
            paste_keys: shared.paste_keys,
            field_listening: None,
            paste_keys_set: None,
            watch_cancel: None,
        }
    }

    async fn run(mut self) {
        let config = self.config.clone();
        self.set_learning(config.stt.learn_from_corrections);
        self.set_paste_keys(config.gnome_paste);
        self.start(config).await;
        while let Flow::Continue = Box::pin(self.step()).await {}
        stop_watch(&mut self.watch_cancel);
        if let Some(loading) = self.loading.take() {
            loading.abort();
        }
        if let Some(session) = self.session.take() {
            session.close().await;
        }
        println!("Stopped.");
    }

    /// Builds the first engine, or fails the status with why it could not be built.
    async fn start(&mut self, config: DesktopConfig) {
        let Some(built) = self.build_interruptible(&config).await else {
            return;
        };
        match built {
            Ok(session) => {
                self.session = Some(session);
                self.load_speech_model();
                self.open_microphone().await;
            }
            Err(failure) => {
                self.fail(failure);
                self.publish_audio();
            }
        }
    }

    /// Builds an engine for `config`; `None` when quitting began first, which drops the load
    /// (and any model download in it) at once.
    async fn build_interruptible(
        &mut self,
        config: &DesktopConfig,
    ) -> Option<Result<Session<S>, Failure>> {
        let Self {
            rig,
            publisher,
            level,
            audio,
            feeding,
            key_state,
            quitting,
            ..
        } = &mut *self;
        let built = tokio::select! {
            biased;
            // An error means the link is gone, which ends the engine too.
            _ = quitting.wait_for(|&quit| quit) => None,
            result = build_session(rig, publisher, level, audio, feeding, key_state, config) => Some(result),
        };
        self.stopping |= built.is_none();
        built
    }

    /// Fetches and loads the speech model in the background, and shows what it is doing until it is ready.
    /// A failure is a notice; the app keeps listening and dictation tries again.
    fn load_speech_model(&mut self) {
        if let Some(loading) = self.loading.take() {
            loading.abort();
        }
        self.publisher.load_started();
        let local = self
            .session
            .as_ref()
            .and_then(|session| session.local.clone());
        let first = local.as_ref().map(|local| *local.steps().borrow());
        if let Some(first) = first {
            println!("{}", load_notice(first));
        }
        self.publisher.loading(first);
        let Some(local) = local else {
            return;
        };
        let publisher = Arc::clone(&self.publisher);
        self.loading = Some(tokio::task::spawn_local(async move {
            load_showing(&local, &publisher).await;
        }));
    }

    /// Loads the model again after its download finished, unless the active entry does not use it or it is loaded.
    fn reload_speech_model(&mut self, downloaded: ListedSpeech) {
        let uses_downloaded = matches!(
            &self.config.stt.entries.active_live().kind,
            LiveKind::OnDevice(active) if downloaded.provides(active)
        );
        let local = self
            .session
            .as_ref()
            .and_then(|session| session.local.as_deref());
        if reload_wanted(uses_downloaded, local) {
            self.load_speech_model();
        }
    }

    fn fail(&mut self, failure: Failure) {
        println!("{}", failure.notice);
        self.publisher.mode(Mode::Failed(failure));
    }
}

async fn build_session<S: Rig>(
    rig: &S,
    publisher: &Arc<Publisher>,
    level: &Arc<watch::Sender<f32>>,
    audio: &watch::Sender<AudioStatus>,
    feeding: &Arc<watch::Sender<bool>>,
    key_state: &watch::Receiver<KeyState>,
    config: &DesktopConfig,
) -> Result<Session<S>, Failure> {
    let gate = InputGate::default();
    let Loaded {
        recognizer,
        wake,
        cues,
        recorder,
        http,
        chat,
        local,
    } = rig.load(config, &gate, publisher).await?;
    let metrics = recorder.metrics();
    let (engine, handle) = Engine::new(
        Parts {
            recognizer,
            chat,
            wake,
            cues,
            gate: gate.clone(),
            http,
            hold: key_state.clone(),
            notice: publisher.notice_sink(),
            status: publisher.status_sink(),
        },
        config,
        recorder,
    );
    tokio::task::spawn_local(follow(
        handle.state(),
        handle.level(),
        Arc::clone(publisher),
        Arc::clone(level),
        audio.subscribe(),
    ));
    println!("Transcribing through {}.", config.speech_source());
    let feeder = Feeder::new(&gate, Arc::clone(feeding));
    Ok(Session {
        engine,
        local,
        handle,
        gate,
        device: config.microphone.clone(),
        metrics,
        microphone: None,
        frames: None,
        feeder,
    })
}

impl<S: Rig> Runner<S> {
    fn publish_audio(&self) {
        let next = AudioStatus {
            selected: self.config.microphone.clone(),
            active: self.session.as_ref().and_then(Session::active_device),
            paused: self.paused,
            problem: self.microphone_problem.clone(),
        };
        self.audio.send_if_modified(|current| {
            if *current == next {
                return false;
            }
            *current = next;
            true
        });
    }

    fn close_microphone(&mut self) {
        if let Some(session) = self.session.as_mut() {
            session.close_microphone();
        }
        self.microphone_problem = None;
        self.level.send_replace(0.0);
        self.publish_audio();
    }

    /// Opens the microphone unless listening is paused; a failure becomes the status.
    async fn open_microphone(&mut self) {
        let mut requests = Requests {
            listening_off: self.paused,
            hold_problem: self.hold_problem.take(),
            ..Requests::default()
        };
        requests.read_queued(&mut self.control);
        self.paused = requests.listening_off;
        self.stopping |= requests.quit;
        self.hold_problem = requests.hold_problem;
        if let Some(model) = requests.reload {
            self.reload_speech_model(model);
        }
        if let Some(config) = requests.pending
            && config != self.config
        {
            self.pending = Some(config);
        }
        if self.stopping || self.pending.is_some() {
            self.publish_audio();
            return;
        }
        if self.paused {
            self.publisher.mode(Mode::Paused);
            self.publish_audio();
            return;
        }
        if self.reopen_failures.is_none() {
            self.publisher.mode(Mode::Starting);
        }
        self.publish_audio();
        let Some(session) = self.session.as_mut() else {
            return;
        };
        match session.open_microphone(&self.rig).await {
            Ok(()) => {
                self.reopen_failures = None;
                self.open_failure = None;
                let model_unloaded = session
                    .local
                    .as_ref()
                    .is_some_and(|local| local.device().is_none());
                self.publisher.microphone_opened(model_unloaded);
            }
            Err(failure) => self.microphone_failed(failure),
        }
        self.publish_audio();
    }

    /// Shows why listening has no microphone and schedules the next attempt to reopen it.
    fn microphone_failed(&mut self, failure: Failure) {
        if self.reopen_failures.is_none() {
            self.fail(failure.clone());
        } else {
            tracing::warn!(notice = failure.notice, "microphone still unavailable");
        }
        self.open_failure = Some(failure);
        self.reopen_failures = Some(self.reopen_failures.map_or(0, |failures| failures + 1));
    }

    /// A clip is the only input: the microphone is not open.
    fn feed_only(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|session| session.frames.is_some() && session.active_device().is_none())
    }

    /// Drops a clip's source once it is finished and puts the microphone failure back.
    fn end_unopened_feed(&mut self) {
        if self
            .session
            .as_ref()
            .and_then(Session::active_device)
            .is_some()
        {
            return;
        }
        if let Some(session) = self.session.as_mut() {
            session.gate.set_enabled(true);
        }
        self.close_microphone();
        if self.paused || self.stopping {
            return;
        }
        if let Some(failure) = self.open_failure.clone() {
            self.fail(failure);
        }
    }

    async fn step(&mut self) -> Flow {
        if self.stopping {
            return Flow::Quit;
        }
        self.show_hold_problem();
        if let Some(config) = self.pending.take() {
            self.apply(config).await;
            return Flow::Continue;
        }
        if self.feed_only() && !*self.feeding.borrow() {
            self.end_unopened_feed();
        }
        let feed_only = self.feed_only();
        let (
            false,
            Some(Session {
                engine,
                frames: Some(frames),
                ..
            }),
        ) = (self.paused, self.session.as_mut())
        else {
            let retry = (!self.paused && self.session.is_some())
                .then_some(self.reopen_failures)
                .flatten()
                .map(backoff);
            self.key.skip();
            return match next(&mut self.control, &mut self.key, retry).await {
                Next::Control(Some(control)) => self.handle(control).await,
                Next::Control(None) => Flow::Quit,
                Next::Reopen => {
                    self.open_microphone().await;
                    Flow::Continue
                }
                Next::Key => {
                    let pressed = pressed(&mut self.key);
                    self.refuse_unheard(pressed);
                    Flow::Continue
                }
            };
        };
        let woke = {
            let mut file_ended = self.feeding.subscribe();
            if feed_only {
                // A ready wake is taken before the file ending; controls keep their turn over that ending.
                tokio::select! {
                    biased;
                    trigger = engine.listen(frames) => Woke::Trigger(trigger),
                    control = self.control.recv() => Woke::Control(control),
                    _ = file_ended.changed() => Woke::FileEnded,
                }
            } else {
                tokio::select! {
                    trigger = engine.listen(frames) => Woke::Trigger(trigger),
                    control = self.control.recv() => Woke::Control(control),
                }
            }
        };
        match woke {
            Woke::Control(Some(control)) => self.handle(control).await,
            Woke::Control(None) => Flow::Quit,
            Woke::FileEnded => {
                self.end_unopened_feed();
                Flow::Continue
            }
            Woke::Trigger(Ok(WakeTrigger::Capture | WakeTrigger::Key)) => {
                Box::pin(self.capture()).await
            }
            Woke::Trigger(Err(error)) => {
                if self.feed_only() {
                    self.end_unopened_feed();
                    return Flow::Continue;
                }
                tracing::warn!(?error, "listening stopped");
                self.close_microphone();
                // A capture that failed with the microphone has said where its text went.
                if !self.publisher.failed() {
                    self.fail(Failure::of(&error));
                }
                self.reopen_failures = Some(0);
                Flow::Continue
            }
        }
    }

    /// Refuses `count` presses of the hold key that came while no engine was listening.
    fn refuse_unheard(&self, count: u64) {
        if count > 0 {
            let refusal = if self.paused {
                Refusal::Paused
            } else {
                Refusal::MicrophoneClosed
            };
            self.refuse_press(refusal, count);
        }
    }

    /// Says that `count` presses of the hold key started nothing, and why.
    fn refuse_press(&self, refusal: Refusal, count: u64) {
        if let Some(session) = &self.session {
            report_refusal(session.engine.recorder(), refusal, count);
        } else {
            println!("{}", refusal.notice());
        }
        self.publisher.refused(refusal);
    }

    /// Acts on a control message while nothing is being captured.
    async fn handle(&mut self, control: Control) -> Flow {
        match control {
            Control::SetListening(on) => self.set_listening(on).await,
            Control::ToggleListening => self.set_listening(self.paused).await,
            Control::Cancel => {
                if let Some(session) = &self.session {
                    session.feeder.cancel();
                }
            }
            Control::Feed(feed) => match self.session.as_mut() {
                // A missing microphone still takes the file. The device stays closed.
                Some(session) if !self.paused => {
                    if session.frames.is_none() {
                        session.frames = Some(session.feeder.without_microphone());
                    }
                    session.feeder.start(feed);
                }
                _ => feed.refuse("Thalvi is not listening."),
            },
            Control::Apply(config) => self.apply(*config).await,
            Control::HoldKeyFailed(notice) => self.hold_problem = Some(notice),
            Control::HoldKeyWorks => {
                self.hold_problem = None;
                if self.publisher.hold_failed() {
                    self.publisher.mode(Mode::Idle);
                }
            }
            Control::Overlay(failure) => self.overlay(failure),
            Control::ReloadSpeechModel(model) => self.reload_speech_model(model),
            Control::DismissError => self.publisher.dismiss_offer(),
            Control::OfferFailed(notice) => {
                let offer = self.publisher.offer();
                self.publisher.mode_with(
                    Mode::Failed(Failure {
                        kind: FailureKind::Other,
                        notice,
                        headline: "Could not switch model".to_owned(),
                        causes: Vec::new(),
                    }),
                    offer,
                );
            }
            Control::RemoveChat(reply) => {
                let result = match self.session.as_mut() {
                    Some(session) => session
                        .engine
                        .remove_chat()
                        .await
                        .map_err(|error| error.to_string()),
                    None => match ModelStore::per_user() {
                        Ok(store) => thalvi_desktop::chat::remove_model(
                            &store,
                            &thalvi_desktop::chat::Build::Cpu.files(),
                        )
                        .await
                        .map_err(|error| error.to_string()),
                        Err(error) => Err(error.to_string()),
                    },
                };
                let _ = reply.send(result);
            }
            Control::RestartIfIdle(restart) => {
                let held = self.key_state.borrow().is_down();
                return answer_restart(restart, self.paused, held, *self.feeding.borrow());
            }
            Control::Quit => return Flow::Quit,
        }
        Flow::Continue
    }

    /// Shows a refused hold key once nothing else is on the status: the failure stays until the
    /// next capture or resumed listening, like any other.
    /// Shows an overlay failure while the engine itself is fine, and clears it on recovery.
    fn overlay(&mut self, failure: Option<Failure>) {
        match failure {
            Some(failure) if !self.publisher.failed() => self.fail(failure),
            None if self.publisher.overlay_failed() => self.publisher.mode(Mode::Idle),
            _ => {}
        }
    }

    fn show_hold_problem(&mut self) {
        if self.paused || self.publisher.failed() {
            return;
        }
        if let Some(notice) = self.hold_problem.take() {
            self.fail(hold_failure(notice));
        }
    }

    async fn set_listening(&mut self, on: bool) {
        if !on {
            self.pause();
            return;
        }
        self.paused = false;
        self.publish_audio();
        let open = self
            .session
            .as_ref()
            .is_some_and(|session| session.frames.is_some());
        if open {
            self.publisher.mode(Mode::Idle);
        } else if self.session.is_some() {
            self.open_microphone().await;
        } else {
            self.start(self.config.clone()).await;
        }
    }

    /// Tells the host the paste-keys switch changed, once at start and when an applied config
    /// changes it. A desktop that always pastes itself answers `Unsupported`, which is ignored.
    fn set_paste_keys(&mut self, on: bool) {
        if self.paste_keys_set != Some(on) {
            self.paste_keys_set = Some(on);
            if let Err(error) = (self.paste_keys)(on)
                && !matches!(error, HostError::Unsupported(_))
            {
                tracing::warn!("The paste-keys switch could not be set: {error}");
            }
        }
    }

    /// Turns the field watch off at once when the switch goes off, and starts or stops the
    /// listener when the switch actually changes.
    fn set_learning(&mut self, on: bool) {
        if !on {
            stop_watch(&mut self.watch_cancel);
        }
        self.watch_enabled.send_replace(on);
        if self.field_listening != Some(on) {
            self.field_listening = Some(on);
            if let Err(limit) = (self.learn_fields)(on) {
                self.learning.limit(limit);
            }
        }
    }

    fn pause(&mut self) {
        self.paused = true;
        self.reopen_failures = None;
        self.close_microphone();
        self.publisher.mode(Mode::Paused);
    }

    /// Brings the stored history within a changed limit now, rather than at the next capture.
    fn take_history(&self, config: &DesktopConfig) {
        if config.history != self.config.history {
            self.history.trim_in_background(config.history);
        }
    }

    /// Applies `config` to the running engine where possible. A failed rebuild keeps the old engine.
    async fn apply(&mut self, config: DesktopConfig) {
        let seq = self.publisher.start_apply();
        if config != self.config {
            // The engine is rebuilt with the microphone it has; a changed one is opened beside it afterwards.
            let wanted = config.microphone.clone();
            let rest = DesktopConfig {
                microphone: self.config.microphone.clone(),
                ..config
            };
            if rest != self.config {
                if !retunes_only(&self.config, &rest) {
                    self.publisher.set_applying(true);
                }
                self.apply_engine(rest).await;
            }
            if !self.stopping && wanted != self.config.microphone {
                self.config.microphone = wanted;
                self.switch_microphone().await;
            }
        }
        self.publisher.finish_apply(seq);
    }

    /// Opens the selected microphone beside the one open, or says why it could not and leaves the
    /// open one running.
    async fn switch_microphone(&mut self) {
        self.microphone_problem = None;
        if let Some(session) = self.session.as_mut()
            && let Err(failure) = session
                .switch_microphone(self.config.microphone.clone())
                .await
        {
            tracing::warn!(
                notice = failure.notice,
                "the selected microphone could not be opened"
            );
            self.microphone_problem = Some(failure.notice);
        }
        self.publish_audio();
    }

    async fn apply_engine(&mut self, config: DesktopConfig) {
        if retunes_only(&self.config, &config) {
            if let Some(session) = self.session.as_mut() {
                session.engine.set_recordings(config.recordings);
                session.engine.set_wake_words(config.wake.enabled());
            }
            self.publisher
                .update(|view| view.wake_words = config.wake.enabled());
            self.take_history(&config);
            self.set_learning(config.stt.learn_from_corrections);
            self.set_paste_keys(config.gnome_paste);
            self.config = config;
            return;
        }
        let mut presses = if let Some(session) = self.session.as_mut() {
            session.engine.stop_listening()
        } else {
            let mut presses = Presses::new(self.key_state.clone());
            presses.skip();
            presses
        };
        self.rebuild(config).await;
        if self.stopping {
            return;
        }
        let count = pressed(&mut presses);
        if let Some(session) = self.session.as_mut()
            && session.frames.is_some()
        {
            session.engine.resume_listening(presses);
        }
        self.refuse_unheard(count);
    }

    /// Closes the microphone and replaces the engine by one built from `config`.
    async fn rebuild(&mut self, config: DesktopConfig) {
        if !self.paused {
            self.publisher.mode(Mode::Starting);
        }
        self.close_microphone();
        let Some(built) = self.build_interruptible(&config).await else {
            return;
        };
        match built {
            Ok(session) => {
                if let Some(old) = self.session.replace(session) {
                    old.close().await;
                }
                self.publisher.update(|view| {
                    view.pauses = config.ending_pause;
                    view.wake_words = config.wake.enabled();
                });
                self.take_history(&config);
                self.set_learning(config.stt.learn_from_corrections);
                self.set_paste_keys(config.gnome_paste);
                self.config = config;
                self.load_speech_model();
                self.open_microphone().await;
            }
            Err(failure) => {
                self.open_microphone().await;
                self.fail(failure);
            }
        }
    }

    /// Takes one capture from the wake word to its delivery.
    #[expect(
        clippy::too_many_lines,
        reason = "one capture's drive, settle and the notes it leaves are one sequence"
    )]
    async fn capture(&mut self) -> Flow {
        stop_watch(&mut self.watch_cancel);
        let bound = {
            let Some(session) = self.session.as_ref() else {
                return Flow::Continue;
            };
            self.delivery.bind(session.engine.recorder()).await
        };
        let window = self.delivery.writing_target(&bound);
        if let Some(window) = &window {
            *self
                .last_writing_window
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(window.clone());
        }
        self.publisher
            .woke(bound.window(), self.delivery.copies_only());
        let mut requests = Requests::default();
        let (mut finished, route, ignored, note, undelivered, behind) = {
            let Self {
                session,
                control,
                delivery,
                history,
                drafts,
                config,
                key,
                publisher,
                hold_problem,
                learning,
                watch_enabled,
                watch_cancel,
                ..
            } = &mut *self;
            let Some(Session {
                engine,
                handle,
                gate,
                frames: Some(frames),
                feeder,
                ..
            }) = session.as_mut()
            else {
                return Flow::Continue;
            };
            requests.hold_problem = hold_problem.take();
            let outcome = Box::pin(drive(
                engine.capture(frames, window),
                control,
                || {
                    handle.cancel();
                    feeder.cancel();
                },
                &mut requests,
            ))
            .await;
            let mut ignored = engine.take_ignored();
            let note = [engine.take_cleanup_note(), engine.take_release_note()]
                .into_iter()
                .flatten()
                .reduce(|said, next| format!("{said} {next}"));
            match outcome {
                None => {
                    // The wake word closed the gate and only a capture opens it again.
                    // The control that ended it never reached the cancel callback.
                    gate.set_enabled(true);
                    feeder.cancel();
                    (None, None, ignored, None, FailureKind::Delivery, false)
                }
                Some(outcome) => {
                    let route = match &outcome {
                        CaptureOutcome::Accepted(request) => Some(request.route),
                        _ => None,
                    };
                    if let (false, Some(route)) = (requests.ended, route) {
                        publisher.mode(Mode::Delivering(route));
                    }
                    let refused = RefCell::new(Vec::new());
                    let cleanup = engine.take_cleanup();
                    let finished = Settling {
                        delivery,
                        history,
                        drafts,
                        config,
                        recorder: engine.recorder(),
                        learning,
                        watch_enabled,
                        watch_cancel,
                    }
                    .settle(
                        &outcome,
                        cleanup.as_ref(),
                        requests.ended,
                        &bound,
                        key,
                        |refusal, count| {
                            report_refusal(engine.recorder(), refusal, count);
                            refused.borrow_mut().push(refusal);
                        },
                    )
                    .await;
                    ignored.extend(refused.into_inner());
                    let behind = matches!(
                        &outcome,
                        CaptureOutcome::Failed {
                            error: CaptureError::Recognizer(RecognizerError::Behind { .. }),
                            ..
                        }
                    );
                    (
                        finished,
                        route,
                        ignored,
                        note,
                        undelivered(&outcome),
                        behind,
                    )
                }
            }
        };
        if let Some(config) = requests.pending.take() {
            self.pending = Some(config);
        }
        self.hold_problem = requests.hold_problem;
        if requests.quit {
            // Nothing is delivered after a quit; what was dictated is already kept.
            return Flow::Quit;
        }
        if let Some(model) = requests.reload {
            self.reload_speech_model(model);
        }
        let lighter = if behind {
            lighter_model(&self.config)
        } else {
            None
        };
        if behind
            && lighter.is_none()
            && let Some(finished) = finished.as_mut()
        {
            finished.notice.push(' ');
            finished.notice.push_str(SERVER_RECOGNIZER_HINT);
        }
        let mode = told(
            noted(delivered(finished, route, undelivered), note),
            &ignored,
        );
        let offer = if matches!(mode, Mode::Failed(_)) {
            lighter
        } else {
            None
        };
        self.publisher.mode_with(mode, offer);
        if requests.listening_off {
            self.pause();
        }
        Flow::Continue
    }
}

/// What becomes of a finished capture: its delivery, unless a control ended the capture first,
/// and its place in the history and as the last draft either way.
struct Settling<'a, H: Host + 'static> {
    delivery: &'a Delivery<H>,
    history: &'a Arc<History>,
    drafts: &'a Arc<Drafts>,
    config: &'a DesktopConfig,
    recorder: &'a Recorder,
    learning: &'a Arc<Learning>,
    watch_enabled: &'a watch::Sender<bool>,
    watch_cancel: &'a mut Option<oneshot::Sender<()>>,
}

impl<H: Host + 'static> Settling<'_, H> {
    /// Delivers `outcome` unless `ended`, calling `refuse` for each press of the hold key
    /// meanwhile, and keeps what was dictated once. An ended capture reaches no host and is kept
    /// as cancelled.
    async fn settle(
        &mut self,
        outcome: &CaptureOutcome,
        cleanup: Option<&(String, String)>,
        ended: bool,
        bound: &Bound<H::Target>,
        key: &mut Presses,
        refuse: impl Fn(Refusal, u64),
    ) -> Option<Finished> {
        let mut finished = if ended {
            None
        } else {
            // The presses so far were the capture's; a later one finds the user waiting.
            key.skip();
            while_delivering(
                self.delivery
                    .finish(outcome, bound, self.config, self.recorder),
                key,
                refuse,
            )
            .await
        };
        let (entry, draft) = self.keep(outcome, cleanup, ended, finished.as_ref(), bound);
        if let Some(field) = finished.as_mut().and_then(|finished| finished.field.take()) {
            match field {
                Err(limit) => self.learning.limit(limit),
                Ok(field) => self.start_watch(outcome, field, entry, draft),
            }
        }
        finished
    }

    fn start_watch(
        &mut self,
        outcome: &CaptureOutcome,
        probe: Box<dyn FieldProbe>,
        entry: Option<oneshot::Receiver<Option<u64>>>,
        draft: Option<u64>,
    ) {
        self.learning.clear_limit();
        let (cancel, cancel_rx) = oneshot::channel();
        stop_watch(self.watch_cancel);
        *self.watch_cancel = Some(cancel);
        let pasted = match outcome {
            CaptureOutcome::Accepted(request) => request.text.clone(),
            _ => String::new(),
        };
        let known = self.config.stt.phrases.phrases().to_vec();
        let enabled = self.watch_enabled.subscribe();
        let (history, drafts, learning) = (
            Arc::clone(self.history),
            Arc::clone(self.drafts),
            Arc::clone(self.learning),
        );
        let history_config = self.config.history;
        let metrics = self.recorder.metrics();
        tokio::spawn(async move {
            let for_probe = pasted.clone();
            let field = tokio::task::spawn_blocking(move || probe.field(&for_probe))
                .await
                .unwrap_or_else(|_| {
                    Err(FieldLimit::Desktop(
                        "Thalvi could not read the field in time.",
                    ))
                });
            let field = match field {
                Ok(field) => field,
                Err(limit) => {
                    learning.limit(limit);
                    return;
                }
            };
            let learned = watch(Ok(field), &pasted, &known, enabled, cancel_rx, &metrics).await;
            if let Some(corrected) = learned.corrected.clone() {
                if let Some(entry) = entry
                    && let Ok(Some(id)) = entry.await
                {
                    // Settings rereads History on the learning event, so the fix is on disk first.
                    let _ = history
                        .set_corrected_in_background(history_config, id, corrected.clone())
                        .await;
                }
                if let Some(id) = draft {
                    drafts.set_corrected(id, corrected);
                }
            }
            learning.offer(learned);
        });
    }

    fn keep(
        &self,
        outcome: &CaptureOutcome,
        cleanup: Option<&(String, String)>,
        ended: bool,
        finished: Option<&Finished>,
        bound: &Bound<H::Target>,
    ) -> (Option<oneshot::Receiver<Option<u64>>>, Option<u64>) {
        let cancelled;
        let kept = match outcome {
            CaptureOutcome::Accepted(request) if ended => {
                cancelled = CaptureOutcome::Cancelled {
                    dictated: Some(request.text.clone()),
                };
                &cancelled
            }
            _ => outcome,
        };
        // A task's text is a command: the window it began in and a draft to resend mean nothing.
        let task = matches!(
            outcome,
            CaptureOutcome::Accepted(request) if request.route == CaptureRoute::Task
        );
        let window = (!task).then(|| bound.window()).flatten();
        let entry = Capture::of(kept, finished, window).map(|mut capture| {
            if let Some((how, _)) = cleanup {
                capture.cleanup = Some(how.clone());
            }
            self.history
                .record_in_background(self.config.history, capture)
        });
        let draft = if !task
            && let Some(draft) =
                Draft::with_raw(kept, finished, bound, cleanup.map(|(_, raw)| raw.clone()))
        {
            Some(self.drafts.offer(draft))
        } else {
            None
        };
        (entry, draft)
    }
}

/// Adds what the hold key's ignored presses came to to the capture's final `mode`: a result stays
/// as it is, and the user is told besides.
fn told(mode: Mode, ignored: &[Refusal]) -> Mode {
    let Some(first) = ignored.first() else {
        return mode;
    };
    let mut distinct: Vec<Refusal> = Vec::new();
    for refusal in ignored {
        if !distinct.contains(refusal) {
            distinct.push(*refusal);
        }
    }
    let extra = distinct
        .iter()
        .map(|refusal| refusal.notice())
        .collect::<Vec<_>>()
        .join(" ");
    match mode {
        Mode::Done { route, notice } => Mode::Done {
            route,
            notice: format!("{notice} {extra}"),
        },
        Mode::Failed(failure) => Mode::Failed(Failure {
            notice: format!("{} {extra}", failure.notice),
            ..failure
        }),
        _ => Mode::Failed(Failure {
            kind: FailureKind::Other,
            notice: extra,
            headline: first.headline().to_owned(),
            causes: Vec::new(),
        }),
    }
}

/// Adds what the capture told the user to its final `mode`, which would otherwise hide it.
fn noted(mode: Mode, note: Option<String>) -> Mode {
    match (mode, note) {
        (Mode::Done { route, notice }, Some(note)) => Mode::Done {
            route,
            notice: format!("{note} {notice}"),
        },
        (Mode::Failed(failure), Some(note)) => Mode::Failed(Failure {
            notice: format!("{note} {}", failure.notice),
            ..failure
        }),
        (mode, _) => mode,
    }
}

/// What the notice says when the model in use cannot keep up and no lighter one is offered.
const SERVER_RECOGNIZER_HINT: &str = "Pick a server recognizer in Settings → Recognition.";

/// The lighter catalog model the active on-device entry could switch to.
fn lighter_model(config: &DesktopConfig) -> Option<LighterModel> {
    let LiveKind::OnDevice(choice) = &config.stt.entries.active_live().kind else {
        return None;
    };
    choice.lighter().map(|model| LighterModel {
        name: model.name(),
        title: model.title(),
    })
}

/// What failed when `outcome` was not delivered: the recognizer, or the capture's delivery.
fn undelivered(outcome: &CaptureOutcome) -> FailureKind {
    match outcome {
        CaptureOutcome::Failed {
            error:
                CaptureError::Recognizer(_)
                | CaptureError::NotReady { .. }
                | CaptureError::ModelDownloading { .. },
            ..
        } => FailureKind::Recognizer,
        _ => FailureKind::Delivery,
    }
}

/// What the status shows once a capture's delivery is over; nothing to show when it had none.
fn delivered(
    finished: Option<Finished>,
    route: Option<CaptureRoute>,
    undelivered: FailureKind,
) -> Mode {
    match (finished, route) {
        (Some(finished), Some(route)) if finished.delivered => {
            println!("{}", finished.notice);
            Mode::Done {
                route,
                notice: finished.notice,
            }
        }
        (Some(finished), _) => {
            println!("{}", finished.notice);
            Mode::Failed(Failure {
                notice: finished.notice,
                headline: finished.headline,
                causes: finished.causes,
                kind: undelivered,
            })
        }
        (None, _) => Mode::Idle,
    }
}

/// The presses of the hold key since it was last looked at, however quickly they came and went.
fn pressed(key: &mut Presses) -> u64 {
    u64::from(key.take().is_some()) + key.take_lost()
}

/// Stops the field watch of an earlier delivery.
fn stop_watch(slot: &mut Option<oneshot::Sender<()>>) {
    if let Some(cancel) = slot.take() {
        let _ = cancel.send(());
    }
}

/// Runs `delivery`, calling `refuse` for each press of the hold key meanwhile.
async fn while_delivering<T>(
    delivery: impl Future<Output = T>,
    key: &mut Presses,
    refuse: impl Fn(Refusal, u64),
) -> T {
    let mut delivery = pin!(delivery);
    loop {
        tokio::select! {
            biased;
            Ok(()) = key.changed() => {
                let pressed = pressed(key);
                if pressed > 0 {
                    refuse(Refusal::Delivering, pressed);
                }
            }
            finished = &mut delivery => return finished,
        }
    }
}

fn report_refusal(recorder: &Recorder, refusal: Refusal, count: u64) {
    refusal.record(recorder, count, None);
    println!("{}", refusal.notice());
}

/// The failure that tells the user the hold key is not working.
fn hold_failure(notice: String) -> Failure {
    Failure {
        kind: FailureKind::Other,
        causes: vec![notice.clone()],
        notice,
        headline: "Hold key unavailable".to_owned(),
    }
}

/// Whether changing from `old` to `new` rebuilds the engine (closing and reopening the microphone).
pub(crate) fn needs_rebuild(old: &DesktopConfig, new: &DesktopConfig) -> bool {
    let rest = DesktopConfig {
        microphone: old.microphone.clone(),
        ..new.clone()
    };
    rest != *old && !retunes_only(old, &rest)
}

/// Whether `new` differs from `old` only in settings a running engine takes without a rebuild.
fn retunes_only(old: &DesktopConfig, new: &DesktopConfig) -> bool {
    *old == DesktopConfig {
        look: old.look,
        recordings: old.recordings,
        history: old.history,
        update_channel: old.update_channel,
        wake: new.wake.clone().with_enabled(old.wake.enabled()),
        stt: thalvi_desktop::config::SttConfig {
            learn_from_corrections: old.stt.learn_from_corrections,
            ..new.stt.clone()
        },
        gnome_paste: old.gnome_paste,
        ..new.clone()
    }
}

/// Answers a request to stop for an update. Only an idle engine agrees, with no hold key down and
/// no clip being fed, and only after `prepare` has saved what the next start needs; a refusal
/// leaves the engine running.
fn answer_restart(restart: Restart, paused: bool, held: bool, feeding: bool) -> Flow {
    let Restart { prepare, reply } = restart;
    if held || feeding {
        let _ = reply.send(Stop::Busy);
        return Flow::Continue;
    }
    match prepare(paused) {
        Ok(()) => {
            let _ = reply.send(Stop::Stopped);
            Flow::Quit
        }
        Err(message) => {
            let _ = reply.send(Stop::Refused(message));
            Flow::Continue
        }
    }
}

/// How long to wait before reopening a microphone that `failures` attempts could not open.
fn backoff(failures: u32) -> Duration {
    const STEPS: [u64; 3] = [1, 2, 5];
    Duration::from_secs(STEPS.get(failures as usize).copied().unwrap_or(5))
}

enum Next {
    Control(Option<Control>),
    Reopen,
    /// The hold key changed.
    Key,
}

/// Waits for the next control or hold key change, or until `retry` has passed.
async fn next(
    control: &mut mpsc::UnboundedReceiver<Control>,
    key: &mut Presses,
    retry: Option<Duration>,
) -> Next {
    let reopen = async {
        match retry {
            Some(delay) => tokio::time::sleep(delay).await,
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        received = control.recv() => Next::Control(received),
        () = reopen => Next::Reopen,
        // A key that cannot change any more is no reason to wake.
        Ok(()) = key.changed() => Next::Key,
    }
}

/// What the user asked for while a capture ran.
#[derive(Default)]
struct Requests {
    /// The latest listening request was off.
    listening_off: bool,
    quit: bool,
    /// A control ended the capture, and nothing later undoes that: the host is not to be acted on.
    ended: bool,
    /// Settings to apply once the capture is over.
    pending: Option<DesktopConfig>,
    /// A refused hold key, to show once the capture is over.
    hold_problem: Option<String>,
    /// A model whose download finished, to load once the capture is over.
    reload: Option<ListedSpeech>,
}

impl Requests {
    /// Notes every message already waiting; true when one of them ends the capture.
    fn read_queued(&mut self, control: &mut mpsc::UnboundedReceiver<Control>) -> bool {
        let mut ends = false;
        while let Ok(received) = control.try_recv() {
            ends |= self.take(Some(received));
        }
        ends
    }

    /// Notes one control message; true when it ends the capture.
    fn take(&mut self, control: Option<Control>) -> bool {
        let ends = self.ends(control);
        self.ended |= ends;
        ends
    }

    fn ends(&mut self, control: Option<Control>) -> bool {
        match control {
            Some(Control::Cancel) => true,
            Some(Control::ToggleListening) => {
                self.listening_off = !self.listening_off;
                self.listening_off
            }
            Some(Control::SetListening(on)) => {
                self.listening_off = !on;
                !on
            }
            Some(Control::Apply(config)) => {
                self.pending = Some(*config);
                false
            }
            Some(Control::HoldKeyFailed(notice)) => {
                self.hold_problem = Some(notice);
                false
            }
            Some(Control::HoldKeyWorks) => {
                self.hold_problem = None;
                false
            }
            Some(Control::Overlay(_) | Control::DismissError | Control::OfferFailed(_)) => false,
            Some(Control::RemoveChat(reply)) => {
                let _ = reply.send(Err(
                    "Wait for the current dictation to finish before removing the chat model."
                        .to_owned(),
                ));
                false
            }
            Some(Control::ReloadSpeechModel(model)) => {
                self.reload = Some(model);
                false
            }
            Some(Control::Feed(feed)) => {
                feed.refuse("Thalvi was busy. Try again in a moment.");
                false
            }
            Some(Control::RestartIfIdle(restart)) => {
                let _ = restart.reply.send(Stop::Busy);
                false
            }
            Some(Control::Quit) | None => {
                self.quit = true;
                true
            }
        }
    }
}

/// Runs `capture` while following the controls; `None` when a control ended it before it
/// started, so it never ran. Every ending control it consumed, even as the capture finished, is
/// kept in `requests.ended`. The engine ignores a cancel that arrives before it starts, so those
/// are read first, and the capture is polled before any later control.
async fn drive<O>(
    capture: impl Future<Output = O>,
    control: &mut mpsc::UnboundedReceiver<Control>,
    cancel: impl Fn(),
    requests: &mut Requests,
) -> Option<O> {
    if requests.read_queued(control) {
        return None;
    }
    let mut capture = pin!(capture);
    loop {
        tokio::select! {
            biased;
            outcome = &mut capture => {
                // What was asked while the capture wound down counts too.
                requests.read_queued(control);
                return Some(outcome);
            }
            received = control.recv(), if !requests.quit => {
                if requests.take(received) {
                    cancel();
                }
            }
        }
    }
}

/// Carries one engine's state and level changes to the publisher until the engine is dropped.
async fn follow(
    mut state: watch::Receiver<EngineState>,
    mut level: watch::Receiver<f32>,
    publisher: Arc<Publisher>,
    level_out: Arc<watch::Sender<f32>>,
    audio: watch::Receiver<AudioStatus>,
) {
    // A new engine starts listening; the engine's own callback publishes every later state in order.
    publisher.update(|view| view.engine = state.borrow_and_update().clone());
    loop {
        tokio::select! {
            changed = state.changed() => {
                if changed.is_err() {
                    break;
                }
                if let EngineState::Capturing { notice: Some(notice), .. } = &*state.borrow_and_update() {
                    println!("{notice}");
                }
            }
            changed = level.changed() => {
                if changed.is_err() {
                    break;
                }
                let next = *level.borrow_and_update();
                let current = audio.borrow();
                level_out.send_replace(if current.paused || current.active.is_none() { 0.0 } else { next });
            }
        }
    }
}

#[cfg(test)]
mod controls;

#[cfg(test)]
mod tests;
