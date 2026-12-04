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
    Desktop, DraftState, FieldDraft, HoldReport, Host, HostError, StatusAnnouncer, WindowApp,
    status_announcer,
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
    WordsWhere, load_notice,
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
    /// The draft of the capture in progress, whose words go to the text field; `None` between
    /// captures.
    draft: Mutex<Option<Arc<dyn FieldDraft>>>,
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
                    words_where: WordsWhere::default(),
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
            draft: Mutex::new(None),
        })
    }

    /// Gives the publisher the capture's draft handle, or drops it when the capture ends.
    fn draft(self: &Arc<Self>, handle: Option<Arc<dyn FieldDraft>>) {
        *self.draft.lock().unwrap_or_else(PoisonError::into_inner) = handle;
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
                let draft = publisher
                    .draft
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone();
                match draft {
                    Some(draft) => {
                        match engine {
                            EngineState::Capturing {
                                committed, partial, ..
                            } => {
                                let partial = partial.as_deref().unwrap_or_default();
                                draft.show(&format!(
                                    "{}{partial}",
                                    crate::overlay::spaced(committed, partial)
                                ));
                            }
                            EngineState::PendingEnding { text, .. } => draft.show(text),
                            _ => {}
                        }
                        // While the field may still take the words, the overlay stays
                        // pill-only; only a field that has refused them shows them, for the
                        // rest of the capture.
                        state.view.words_where = match draft.state() {
                            DraftState::Opening | DraftState::Showing => WordsWhere::Field,
                            DraftState::Unavailable | DraftState::MaybeInField => {
                                WordsWhere::Overlay
                            }
                        };
                    }
                    None => state.view.words_where = WordsWhere::Overlay,
                }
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
            self.delivery
                .bind(&self.config, session.engine.recorder())
                .await
        };
        self.publisher.draft(bound.draft().cloned());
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
                publisher.draft(None);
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
        // The capture is over: its draft is dropped with the publisher's handle and the bound
        // window, cleared without blocking, and never committed.
        self.publisher.draft(None);
        if let Some(session) = self.session.as_ref() {
            self.delivery.drain_input_calls(session.engine.recorder());
        }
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
        live_words: old.live_words,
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

/// Counts down to a lower bound and returns the number of steps taken.
pub fn pr_mutants_timeout_probe(mut remaining: u32, floor: u32) -> u32 {
    let mut processed = 0u32;
    while remaining > floor {
        remaining = remaining.saturating_sub(1);
        processed = processed.saturating_add(1);
    }
    processed
}

#[cfg(test)]
mod tests {
    #[test]
    fn countdown_takes_one_step_per_item() {
        assert_eq!(super::pr_mutants_timeout_probe(2, 0), 2);
    }
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;
    use std::future::Future;
    use std::rc::Rc;
    use std::time::Duration;

    use thalvi_desktop::device::{Download, Export};
    use thalvi_desktop::local::{LocalRecognizer, ModelSource};
    use thalvi_desktop::models::{self, CatalogHead, CatalogSpeech};

    fn cpu_files(model: CatalogSpeech) -> Download {
        Download {
            export: Export::Cpu,
            size: model.assets().size(),
        }
    }

    fn gpu_files() -> Download {
        let Some(assets) = CatalogSpeech::Unified160ms.gpu_assets() else {
            panic!("Nemotron Unified has GPU files");
        };
        Download {
            export: Export::Gpu,
            size: assets.size(),
        }
    }

    use super::*;
    use crate::overlay::Visibility;
    use crate::tray::title;
    use thalvi_desktop::host::{DraftLimit, DraftState, FieldWords};

    #[test]
    fn stopped_is_not_reported_until_background_writes_finish() {
        let (link, mut ends, stopped) = EngineLink::wire(&feed_config(), false);
        let (writing, started) = std_mpsc::channel();
        let (release, pending) = std_mpsc::channel();
        let (quitting, quit) = std_mpsc::channel();
        let (returned, status) = std_mpsc::channel();
        let closing = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap();
            drop(runtime.spawn_blocking(move || {
                writing.send(()).unwrap();
                pending.recv_timeout(Duration::from_secs(5)).unwrap();
            }));
            finish_runtime(runtime, &stopped);
        });
        started.recv_timeout(Duration::from_secs(5)).unwrap();
        let caller = std::thread::spawn(move || {
            quitting.send(()).unwrap();
            link.quit();
            returned.send(()).unwrap();
        });
        quit.recv_timeout(Duration::from_secs(5)).unwrap();
        let premature = status.recv_timeout(Duration::from_millis(100));
        release.send(()).unwrap();
        closing.join().unwrap();
        caller.join().unwrap();
        assert!(matches!(ends.control.try_recv(), Ok(Control::Quit)));
        assert!(
            matches!(premature, Err(std_mpsc::RecvTimeoutError::Timeout)),
            "quit acknowledged a pending write"
        );
        status.recv_timeout(Duration::from_secs(5)).unwrap();
    }

    #[test]
    fn a_refused_press_tells_followers_even_when_the_failure_is_already_the_status() {
        let (out, mut status) = watch::channel(Status::Paused);
        let publisher = Publisher::new(out, EndingPauses::default());
        let cases = [
            (Refusal::MicrophoneClosed, "Microphone closed — key ignored"),
            (Refusal::Paused, "Paused — key ignored"),
            (Refusal::Paused, "Paused — key ignored"),
            (Refusal::MicrophoneClosed, "Paused — key ignored"),
        ];
        for (refusal, headline) in cases {
            status.borrow_and_update();
            publisher.refused(refusal);
            assert!(status.has_changed().unwrap(), "{refusal:?}");
            assert!(
                matches!(&*status.borrow(), Status::Failed { headline: shown, .. } if *shown == headline),
                "{refusal:?}"
            );
        }
    }

    #[test]
    fn a_queued_rebuild_is_published_while_the_capture_keeps_its_status() {
        let (out, status) = watch::channel(Status::Paused);
        let publisher = Publisher::new(out, EndingPauses::default());
        let mut queued = publisher.rebuilding.subscribe();
        publisher.mode(Mode::Idle);
        publisher.update(|view| {
            view.engine = EngineState::Capturing {
                committed: "keep speaking".to_owned(),
                partial: None,
                notice: None,
            };
        });
        assert!(!*queued.borrow());
        assert!(!queued.has_changed().unwrap(), "no rebuild was queued");

        publisher.queue_rebuild();
        assert!(queued.has_changed().unwrap(), "the rebuild was queued");
        assert!(
            *queued.borrow_and_update(),
            "the next dictation waits for the rebuild"
        );
        assert!(
            matches!(&*status.borrow(), Status::Capturing { .. }),
            "the running capture is not loading"
        );

        let seq = publisher.start_apply();
        publisher.set_applying(true);
        assert!(
            !queued.has_changed().unwrap(),
            "the rebuild is still pending"
        );

        publisher.finish_apply(seq);
        assert!(queued.has_changed().unwrap(), "the rebuild finished");
        assert!(!*queued.borrow(), "the rebuild is done");
    }

    #[test]
    fn a_field_draft_keeps_the_overlay_pill_only_until_the_field_refuses_the_words() {
        let (out, status) = watch::channel(Status::Paused);
        let publisher = Publisher::new(out, EndingPauses::default());
        publisher.mode(Mode::Idle);
        let draft = Arc::new(TestDraft::default());
        publisher.draft(Some(Arc::clone(&draft) as Arc<dyn FieldDraft>));
        let sink = publisher.status_sink();
        let capturing = |committed: &str, partial: Option<&str>| EngineState::Capturing {
            committed: committed.to_owned(),
            partial: partial.map(str::to_owned),
            notice: None,
        };
        let words_in_field = |status: &Status| match status {
            Status::Capturing { words_in_field, .. } => *words_in_field,
            other => panic!("expected a capturing status, got {other:?}"),
        };

        // While the draft is still opening, the overlay is already pill-only.
        sink(Feedback::State(&capturing("hello", Some("wor"))));
        assert_eq!(
            draft.shown(),
            ["hello wor"],
            "every published state's draft words go to the field in order"
        );
        assert!(
            words_in_field(&status.borrow()),
            "while the draft is opening, the overlay shows no draft line"
        );

        draft.set_state(DraftState::Showing);
        sink(Feedback::State(&capturing("hello world", None)));
        assert_eq!(draft.shown(), ["hello wor", "hello world"]);
        assert!(
            words_in_field(&status.borrow()),
            "the overlay omits the words while they show in the field"
        );

        draft.set_state(DraftState::Unavailable);
        sink(Feedback::State(&capturing("hello world", Some("again"))));
        assert_eq!(
            draft.shown(),
            ["hello wor", "hello world", "hello world again"]
        );
        assert!(
            !words_in_field(&status.borrow()),
            "once the field has refused the words, the overlay shows them"
        );
        sink(Feedback::State(&capturing(
            "hello world again",
            Some("now"),
        )));
        assert!(
            !words_in_field(&status.borrow()),
            "the fallback sticks for the remainder of the capture"
        );

        draft.set_state(DraftState::MaybeInField);
        let after_refocus = "hello world again now today";
        sink(Feedback::State(&capturing(after_refocus, None)));
        assert_eq!(
            draft.shown().last().map(String::as_str),
            Some(after_refocus)
        );
        assert!(
            !words_in_field(&status.borrow()),
            "after focus left and returned, the overlay shows the words"
        );

        publisher.draft(None);
        sink(Feedback::State(&capturing("more", None)));
        assert_eq!(draft.shown().len(), 5, "no draft, no words to a field");
        assert!(matches!(
            &*status.borrow(),
            Status::Capturing {
                words_in_field: false,
                ..
            }
        ));

        let draft = Arc::new(TestDraft::default());
        draft.set_state(DraftState::Showing);
        publisher.draft(Some(Arc::clone(&draft) as Arc<dyn FieldDraft>));
        sink(Feedback::State(&capturing(
            "last month finish dictation",
            None,
        )));
        assert_eq!(draft.shown(), ["last month finish dictation"]);
        sink(Feedback::State(&EngineState::PendingEnding {
            route: CaptureRoute::Paste,
            text: "last month".to_owned(),
            waiting_for_quiet: false,
            preview: None,
        }));
        assert_eq!(
            draft.shown().last().map(String::as_str),
            Some("last month"),
            "once the ending is heard, the field shows the pending text"
        );
        sink(Feedback::State(&capturing("last month", Some("now"))));
        assert_eq!(
            draft.shown().last().map(String::as_str),
            Some("last month now"),
            "speech resumed during the ending takes the preview back to the live words"
        );
    }

    #[test]
    fn a_desktop_that_only_copies_names_no_window_and_labels_the_countdown_a_copy() {
        for (copies, target) in [(true, None), (false, Some("kitty"))] {
            let (out, status) = watch::channel(Status::Paused);
            let publisher = Publisher::new(out, EndingPauses::default());
            publisher.mode(Mode::Idle);
            publisher.update(|view| {
                view.engine = EngineState::PendingEnding {
                    route: CaptureRoute::Submit,
                    text: "hi".to_owned(),
                    waiting_for_quiet: false,
                    preview: None,
                };
            });
            publisher.woke(Some("kitty".to_owned()), copies);
            assert!(
                matches!(
                    &*status.borrow(),
                    Status::Pending { target: shown, copies: counted, .. }
                        if shown.as_deref() == target && *counted == copies
                ),
                "{copies}: {:?}",
                *status.borrow()
            );
        }
    }

    #[tokio::test]
    async fn the_overlay_stays_hidden_while_a_model_on_disk_loads_and_shows_each_download_by_name()
    {
        let cpu = cpu_files(CatalogSpeech::Nemotron160ms);
        let gpu = gpu_files();
        let cases = [
            (
                "from disk",
                Step::Reading,
                false,
                "Loading the speech model.",
            ),
            (
                "the CPU files",
                Step::Fetching(cpu),
                true,
                "Loading the speech model. Downloading about 662 MB.",
            ),
            (
                "the GPU files",
                Step::Fetching(gpu),
                true,
                "Loading the speech model. Downloading the model for the GPU, about 1.3 GB.",
            ),
        ];
        let (out, status) = watch::channel(Status::Paused);
        let publisher = Publisher::new(out, EndingPauses::default());
        let shown = || Visibility::of(&status.borrow(), true) == Visibility::Show;

        publisher.mode(Mode::Starting);
        assert_eq!(title(&status.borrow()), "Thalvi: starting");
        assert!(!shown(), "starting the engine");
        publisher.mode(Mode::Idle);
        for (case, step, overlay, notice) in cases {
            publisher.loading(Some(step));
            assert_eq!(shown(), overlay, "{case}: loading the model");
            assert_eq!(title(&status.borrow()), "Thalvi: starting", "{case}");
            assert_eq!(
                *status.borrow(),
                Status::Loading {
                    notice: notice.to_owned(),
                    downloading: overlay
                },
                "{case}: the notice"
            );
        }

        publisher.loading(None);
        assert!(!shown(), "loaded");
        assert_eq!(title(&status.borrow()), "Thalvi: listening");
    }

    /// Takes the steps it is told to, one at a time, and then fails or loads.
    struct Scripted {
        gate: std::sync::Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
        fails: bool,
    }

    struct NoModel;

    struct NoStream;

    impl thalvi_desktop::local::SpeechStream for NoStream {
        fn accept(
            &mut self,
            _frame: &thalvi_desktop::frame::Frame,
        ) -> Result<
            Vec<thalvi_desktop::recognizer::RecognizerEvent>,
            thalvi_desktop::recognizer::RecognizerError,
        > {
            Ok(Vec::new())
        }
    }

    impl thalvi_desktop::local::SpeechModel for NoModel {
        type Stream = NoStream;

        fn device(&self) -> thalvi_desktop::device::Device {
            thalvi_desktop::device::Device::Cpu(thalvi_desktop::device::Fallback::CpuModel)
        }

        fn stream(&self) -> NoStream {
            NoStream
        }
    }

    impl ModelSource for Scripted {
        type Model = NoModel;

        async fn load(
            &self,
            step: impl Fn(Step) + Send + Sync,
        ) -> Result<NoModel, thalvi_desktop::recognizer::RecognizerError> {
            step(Step::Fetching(gpu_files()));
            let gate = self.gate.lock().unwrap().take().unwrap();
            let _ = gate.await;
            step(Step::Fetching(cpu_files(CatalogSpeech::Unified160ms)));
            if self.fails {
                Err(thalvi_desktop::recognizer::RecognizerError::said(
                    "Could not download the speech model.",
                ))
            } else {
                Ok(NoModel)
            }
        }
    }

    #[tokio::test]
    async fn a_model_load_shows_each_step_it_takes_and_then_nothing_or_its_failure() {
        let failed = Mode::Failed(Failure {
            kind: FailureKind::Recognizer,
            notice:
                "Could not download the speech model. Dictation will try again when you start it."
                    .to_owned(),
            headline: "Speech recognition failed — Settings".to_owned(),
            causes: Vec::new(),
        });
        for (case, fails, mode, shown, opened) in [
            ("loads", false, Mode::Idle, Mode::Idle, Mode::Idle),
            ("fails", true, Mode::Idle, failed.clone(), failed.clone()),
            (
                "fails while paused",
                true,
                Mode::Paused,
                Mode::Paused,
                failed.clone(),
            ),
        ] {
            let (release, gate) = tokio::sync::oneshot::channel();
            let local = LocalRecognizer::new(
                Scripted {
                    gate: std::sync::Mutex::new(Some(gate)),
                    fails,
                },
                "test",
                "test",
                Recorder::disabled().metrics(),
            );
            let (out, status) = watch::channel(Status::Paused);
            let publisher = Publisher::new(out, EndingPauses::default());
            publisher.mode(mode.clone());
            let load = load_showing(&local, &publisher);
            tokio::pin!(load);

            tokio::time::timeout(Duration::from_secs(5), async {
                tokio::select! {
                    () = &mut load => panic!("{case}: finished before the GPU download was shown"),
                    () = async {
                        while publisher.view().loading != Some(Step::Fetching(gpu_files())) {
                            tokio::task::yield_now().await;
                        }
                    } => {}
                }
            })
            .await
            .unwrap_or_else(|_| panic!("{case}: the GPU download is never shown"));
            if mode == Mode::Idle {
                let notice =
                    "Loading the speech model. Downloading the model for the GPU, about 1.3 GB.";
                assert_eq!(
                    *status.borrow(),
                    Status::Loading {
                        notice: notice.to_owned(),
                        downloading: true
                    },
                    "{case}: the step is shown"
                );
            }
            release.send(()).unwrap();
            load.await;
            assert_eq!(publisher.view().loading, None, "{case}: loading ends");
            assert_eq!(publisher.view().mode, shown, "{case}");
            publisher.microphone_opened(local.device().is_none());
            assert_eq!(
                publisher.view().mode,
                opened,
                "{case}: the microphone opens"
            );
        }
    }

    /// Fails its first load and loads after that.
    struct FailsOnce(std::sync::atomic::AtomicBool);

    impl ModelSource for FailsOnce {
        type Model = NoModel;

        fn load(
            &self,
            _step: impl Fn(Step) + Send + Sync,
        ) -> impl Future<Output = Result<NoModel, thalvi_desktop::recognizer::RecognizerError>>
        {
            std::future::ready(if self.0.swap(false, std::sync::atomic::Ordering::SeqCst) {
                Err(thalvi_desktop::recognizer::RecognizerError::said(
                    "Could not download the speech model.",
                ))
            } else {
                Ok(NoModel)
            })
        }
    }

    fn other_failure() -> Mode {
        Mode::Failed(Failure {
            kind: FailureKind::Other,
            notice: "No microphone.".to_owned(),
            headline: "No microphone".to_owned(),
            causes: Vec::new(),
        })
    }

    #[tokio::test]
    async fn a_download_after_a_failed_load_takes_the_failure_off_and_the_reload_shows_loading_then_idle()
     {
        let local = LocalRecognizer::new(
            FailsOnce(std::sync::atomic::AtomicBool::new(true)),
            "test",
            "test",
            Recorder::disabled().metrics(),
        );
        let (out, status) = watch::channel(Status::Paused);
        let publisher = Publisher::new(out, EndingPauses::default());
        publisher.mode(Mode::Idle);
        load_showing(&local, &publisher).await;
        assert!(
            matches!(*status.borrow(), Status::Failed { .. }),
            "the load failed"
        );
        assert!(reload_wanted(true, Some(&local)), "the model is not loaded");

        publisher.load_started();
        publisher.loading(Some(Step::Reading));
        assert!(
            matches!(*status.borrow(), Status::Loading { .. }),
            "the failure gives way to loading"
        );
        load_showing(&local, &publisher).await;
        assert_eq!(*status.borrow(), Status::Listening);
        assert!(!reload_wanted(true, Some(&local)), "a loaded model is kept");
    }

    #[tokio::test]
    async fn a_reload_takes_off_only_the_failure_a_model_load_showed() {
        for (case, then, shown) in [
            ("another failure", other_failure(), other_failure()),
            ("paused", Mode::Paused, Mode::Paused),
        ] {
            let local = LocalRecognizer::new(
                FailsOnce(std::sync::atomic::AtomicBool::new(true)),
                "test",
                "test",
                Recorder::disabled().metrics(),
            );
            let (out, _status) = watch::channel(Status::Paused);
            let publisher = Publisher::new(out, EndingPauses::default());
            publisher.mode(Mode::Idle);
            load_showing(&local, &publisher).await;
            publisher.mode(then);
            publisher.load_started();
            assert_eq!(publisher.view().mode, shown, "{case}");
        }
    }

    #[tokio::test]
    async fn a_finished_download_reloads_only_the_active_model_when_it_is_not_loaded() {
        let loaded = LocalRecognizer::new(
            FailsOnce(std::sync::atomic::AtomicBool::new(false)),
            "test",
            "test",
            Recorder::disabled().metrics(),
        );
        loaded.load().await.unwrap();
        let unloaded = LocalRecognizer::new(
            FailsOnce(std::sync::atomic::AtomicBool::new(false)),
            "test",
            "test",
            Recorder::disabled().metrics(),
        );
        for (case, uses_downloaded, local, expected) in [
            ("active and not loaded", true, Some(&unloaded), true),
            ("not the active model", false, Some(&unloaded), false),
            ("active and loaded", true, Some(&loaded), false),
            ("no on-device recognizer", true, None, false),
        ] {
            assert_eq!(reload_wanted(uses_downloaded, local), expected, "{case}");
        }
    }

    #[test]
    fn a_download_a_file_or_an_update_request_during_a_capture_ends_nothing() {
        let mut requests = Requests::default();
        let downloaded = ListedSpeech::Catalog(CatalogSpeech::ALL[0]);
        assert!(!requests.take(Some(Control::ReloadSpeechModel(downloaded))));
        assert_eq!(
            requests.reload,
            Some(downloaded),
            "a finished download is kept for after the capture"
        );

        let (feed, mut ended) = Feed::new(Clip::from_frames(Vec::new()));
        assert!(!requests.take(Some(Control::Feed(feed))));
        assert!(!requests.ended);
        assert_eq!(
            ended.try_recv(),
            Ok(FeedEnd::Refused("Thalvi was busy. Try again in a moment."))
        );

        let (reply, mut answer) = oneshot::channel();
        let restart = Restart::new(|_| panic!("a busy engine saves nothing"), reply);
        assert!(!requests.take(Some(Control::RestartIfIdle(restart))));
        assert!(!requests.ended && !requests.quit);
        assert_eq!(answer.try_recv(), Ok(Stop::Busy));

        let (reply, mut answer) = oneshot::channel();
        assert!(!requests.take(Some(Control::RemoveChat(reply))));
        assert!(!requests.ended && !requests.quit);
        assert_eq!(
            answer.try_recv(),
            Ok(Err(
                "Wait for the current dictation to finish before removing the chat model."
                    .to_owned()
            ))
        );
    }

    const WAIT: Duration = Duration::from_secs(5);

    /// The loading notice now, and whether the overlay shows.
    fn loading_now(status: &watch::Receiver<Status>) -> (String, bool) {
        let status = status.borrow();
        match &*status {
            Status::Loading { notice, .. } => (
                notice.clone(),
                Visibility::of(&status, true) == Visibility::Show,
            ),
            other => panic!("not loading: {other:?}"),
        }
    }

    /// Waits for the next status change, then returns [`loading_now`].
    async fn next_loading(status: &mut watch::Receiver<Status>) -> (String, bool) {
        tokio::time::timeout(WAIT, status.changed())
            .await
            .expect("the status changed")
            .expect("the publisher lives");
        loading_now(status)
    }

    /// Takes the steps it is sent, and loads when the sender is dropped.
    struct Streamed(std::sync::Mutex<Option<mpsc::UnboundedReceiver<Step>>>);

    impl ModelSource for Streamed {
        type Model = NoModel;

        async fn load(
            &self,
            step: impl Fn(Step) + Send + Sync,
        ) -> Result<NoModel, thalvi_desktop::recognizer::RecognizerError> {
            let mut steps = self.0.lock().unwrap().take().unwrap();
            while let Some(next) = steps.recv().await {
                step(next);
            }
            Ok(NoModel)
        }
    }

    /// A load of a model being downloaded, driven by the returned sender, and the status it publishes.
    fn loading_download() -> (
        mpsc::UnboundedSender<Step>,
        Arc<Publisher>,
        JoinHandle<()>,
        watch::Receiver<Status>,
    ) {
        let (out, mut status) = watch::channel(Status::Paused);
        let publisher = Publisher::new(out, EndingPauses::default());
        publisher.mode(Mode::Idle);
        publisher.loading(Some(Step::Fetching(cpu_files(
            CatalogSpeech::Nemotron160ms,
        ))));
        status.mark_unchanged();
        let (steps, received) = mpsc::unbounded_channel();
        let local = Arc::new(LocalRecognizer::new(
            Streamed(std::sync::Mutex::new(Some(received))),
            "test",
            "test",
            Recorder::disabled().metrics(),
        ));
        let load = tokio::task::spawn_local({
            let publisher = Arc::clone(&publisher);
            async move { load_showing(&local, &publisher).await }
        });
        (steps, publisher, load, status)
    }

    #[tokio::test]
    async fn the_loading_notice_follows_a_download_once_per_percent_and_ends_with_the_model_loading()
     {
        LocalSet::new()
            .run_until(async {
                let (steps, _publisher, load, mut status) = loading_download();
                let cpu = cpu_files(CatalogSpeech::Nemotron160ms);
                let gpu = gpu_files();
                let mut shown = vec![loading_now(&status)];
                for (step, changes) in [
                    (Step::Downloading(cpu, 0), true),
                    (Step::Downloading(cpu, 0), false),
                    (Step::Downloading(cpu, 1), true),
                    (Step::Downloading(cpu, 100), true),
                    (Step::Reading, true),
                    (Step::Fetching(gpu), true),
                    (Step::Downloading(gpu, 50), true),
                    (Step::Reading, true),
                ] {
                    steps.send(step).unwrap();
                    if changes {
                        shown.push(next_loading(&mut status).await);
                    }
                }
                drop(steps);
                tokio::time::timeout(WAIT, load).await.unwrap().unwrap();

                let download = |text: &str| (text.to_owned(), true);
                let reading = ("Loading the speech model.".to_owned(), false);
                assert_eq!(
                    shown,
                    [
                        download("Loading the speech model. Downloading about 662 MB."),
                        download("Downloading the speech model, about 662 MB \u{2014} 0%"),
                        download("Downloading the speech model, about 662 MB \u{2014} 1%"),
                        download("Downloading the speech model, about 662 MB \u{2014} 100%"),
                        reading.clone(),
                        download(
                            "Loading the speech model. Downloading the model for the GPU, about 1.3 GB."
                        ),
                        download("Downloading the model for the GPU, about 1.3 GB \u{2014} 50%"),
                        reading,
                    ]
                );
                assert_eq!(*status.borrow(), Status::Listening);
            })
            .await;
    }

    #[tokio::test]
    async fn the_overlay_shows_a_wake_download_only_while_a_missing_file_downloads() {
        let config = WakeConfig::default();
        let cached = [
            models::MELSPECTROGRAM,
            models::EMBEDDING,
            CatalogHead::HeyThalvi.asset(),
        ];
        let failed = Mode::Failed(Failure {
            kind: FailureKind::Other,
            notice: "Could not download the model.".to_owned(),
            headline: "Download failed".to_owned(),
            causes: Vec::new(),
        });
        // A retry after a failed download starts from Paused (the tray) or Failed (Settings).
        let starts = [Mode::Starting, Mode::Idle, Mode::Paused, failed];
        for (case, files, downloads) in [
            ("cached dictation assets", cached.len(), false),
            ("missing dictation head", cached.len() - 1, true),
        ] {
            let dir = std::env::temp_dir().join(format!(
                "thalvi-wake-load-{}-{}",
                case.replace(' ', "-"),
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            for asset in &cached[..files] {
                std::fs::File::create(dir.join(asset.file_name))
                    .unwrap()
                    .set_len(asset.size)
                    .unwrap();
            }
            let store = ModelStore::in_dir(&dir);
            for (start, load_fails) in starts.iter().flat_map(|mode| [(mode, false), (mode, true)])
            {
                let case = format!("{case}, from {start:?}, load fails: {load_fails}");
                let (out, status) = watch::channel(Status::Paused);
                let publisher = Publisher::new(out, EndingPauses::default());
                publisher.mode(start.clone());
                let before = status.borrow().clone();
                let download = Status::Loading {
                    notice: WAKE_DOWNLOAD_NOTICE.to_owned(),
                    downloading: true,
                };

                let result = load_wake(&publisher, &config, &store, async {
                    if downloads {
                        assert_eq!(*status.borrow(), download, "{case}: while loading");
                        assert_eq!(
                            Visibility::of(&status.borrow(), true),
                            Visibility::Show,
                            "{case}: overlay while loading"
                        );
                    } else {
                        assert_eq!(*status.borrow(), before, "{case}: nothing to announce");
                    }
                    if load_fails {
                        Err("no network")
                    } else {
                        Ok(())
                    }
                })
                .await;

                assert_eq!(result.is_err(), load_fails, "{case}");
                if downloads {
                    assert_eq!(title(&status.borrow()), "Thalvi: starting", "{case}: after");
                } else {
                    assert_eq!(*status.borrow(), before, "{case}: after");
                }
            }
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_press_reaches_the_status_without_another_capture() {
        use thalvi_desktop::engine::fakes::{FakeCuePlayer, FakeFrames, FakeWake};
        use thalvi_desktop::hold::{Action, KeyBind, KeyMode, KeyName};
        use thalvi_desktop::recognizer::FakeRecognizer;

        LocalSet::new().run_until(async {
            let (out, mut status) = watch::channel(Status::Listening);
            let publisher = Publisher::new(out, EndingPauses::default());
            publisher.mode(Mode::Idle);
            let gate = InputGate::default();
            let (mut frames, _feed) = FakeFrames::new(&gate);
            let (wake, wake_control) = FakeWake::new();
            let (cues, _cue_control) = FakeCuePlayer::new();
            let (recognizer, _server) = FakeRecognizer::new();
            let (input, hold) = HoldInput::new();
            let (mut engine, _) = Engine::new(Parts {
                chat: None,
                recognizer, wake, cues, gate, hold,
                http: reqwest::Client::new(),
                notice: publisher.notice_sink(),
                status: publisher.status_sink(),
            }, &DesktopConfig::from_json_str("{}").unwrap(), Recorder::disabled());
            let listening = tokio::task::spawn_local(async move { engine.listen(&mut frames).await });
            tokio::time::timeout(Duration::from_secs(5), async {
                while wake_control.resets() == 0 { tokio::task::yield_now().await; }
            }).await.unwrap();
            input.set(true);
            input.set(false);
            tokio::time::timeout(Duration::from_secs(5), status.changed()).await.unwrap().unwrap();
            assert!(matches!(
                &*status.borrow(),
                Status::Failed { notice, headline, .. }
                    if notice == Refusal::TooQuick.notice() && headline == Refusal::TooQuick.headline()
            ));
            publisher.mode(Mode::Idle);
            input.key(0, &KeyBind::new(Action::Dictate, KeyMode::Stop, KeyName::f9()), true);
            tokio::time::timeout(Duration::from_secs(5), status.wait_for(|current| matches!(
                current,
                Status::Failed { notice, headline, .. }
                    if notice == Refusal::NothingToStop.notice() && headline == Refusal::NothingToStop.headline()
            ))).await.unwrap().unwrap();
            listening.abort();
            let _ = listening.await;

            publisher.mode(Mode::Idle);
            publisher.update(|view| view.engine = EngineState::Capturing {
                committed: "keep speaking".to_owned(), partial: None,
                notice: None,
            });
            publisher.notice_sink()(Refusal::Capturing.notice());
            assert!(matches!(&*status.borrow(), Status::Capturing { committed, .. } if committed == "keep speaking"));
        }).await;
    }

    /// A capture that, like the engine's, forgets cancels sent before it starts and ends on the
    /// next one.
    async fn capture(cancels: &watch::Sender<u64>, started: &Cell<bool>) -> &'static str {
        let mut cancelled = cancels.subscribe();
        cancelled.borrow_and_update();
        started.set(true);
        let _ = cancelled.changed().await;
        "cancelled"
    }

    /// Runs `drive` after sending `before` and, once the capture runs, `during`.
    async fn run(
        before: Vec<Control>,
        during: Vec<Control>,
    ) -> (Option<&'static str>, Requests, bool) {
        let (sender, mut control) = mpsc::unbounded_channel();
        let (cancels, _) = watch::channel(0_u64);
        let started = Cell::new(false);
        let mut requests = Requests::default();
        for message in before {
            sender.send(message).unwrap();
        }
        let driven = drive(
            capture(&cancels, &started),
            &mut control,
            || {
                cancels.send_modify(|count| *count += 1);
            },
            &mut requests,
        );
        let sending = async {
            tokio::task::yield_now().await;
            for message in during {
                sender.send(message).unwrap();
            }
        };
        let (outcome, ()) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(driven, sending)
        })
        .await
        .expect("the capture was never cancelled");
        (outcome, requests, started.get())
    }

    #[tokio::test(start_paused = true)]
    async fn a_control_ends_the_capture_before_it_starts_or_cancels_it_during() {
        for during in [false, true] {
            for (control, quit, listening_off) in [
                (Control::Quit, true, false),
                (Control::Cancel, false, false),
                (Control::SetListening(false), false, true),
                (Control::ToggleListening, false, true),
            ] {
                let label = format!("{control:?} during {during}");
                let (outcome, requests, started) = if during {
                    run(vec![], vec![control]).await
                } else {
                    run(vec![control], vec![]).await
                };
                assert_eq!(outcome, during.then_some("cancelled"), "{label}");
                assert_eq!(started, during, "{label}");
                assert_eq!(requests.quit, quit, "{label}");
                assert_eq!(requests.listening_off, listening_off, "{label}");
            }
        }
    }

    /// What an engine answers to a request to stop for an update, whether it quits, and what the
    /// request saved for the next start.
    fn restart_answer(
        paused: bool,
        (held, fed): (bool, bool),
        save_fails: bool,
    ) -> (Stop, bool, Vec<bool>) {
        let saved = Arc::new(Mutex::new(Vec::new()));
        let (reply, mut answer) = oneshot::channel();
        let restart = Restart::new(
            {
                let saved = Arc::clone(&saved);
                move |paused| {
                    saved.lock().unwrap().push(paused);
                    if save_fails {
                        Err("The restart note could not be saved.".to_owned())
                    } else {
                        Ok(())
                    }
                }
            },
            reply,
        );
        let flow = answer_restart(restart, paused, held, fed);
        let saved = saved.lock().unwrap().clone();
        (
            answer.try_recv().unwrap(),
            matches!(flow, Flow::Quit),
            saved,
        )
    }

    #[test]
    fn only_an_idle_engine_stops_for_an_update_after_saving_whether_it_was_paused() {
        let refused = || Stop::Refused("The restart note could not be saved.".to_owned());
        for (paused, held, fed, save_fails, answer, quits, saved) in [
            (false, false, false, false, Stop::Stopped, true, vec![false]),
            (true, false, false, false, Stop::Stopped, true, vec![true]),
            (false, true, false, false, Stop::Busy, false, vec![]),
            (true, false, true, false, Stop::Busy, false, vec![]),
            (false, false, false, true, refused(), false, vec![false]),
        ] {
            assert_eq!(
                restart_answer(paused, (held, fed), save_fails),
                (answer, quits, saved),
                "paused {paused}, held {held}, fed {fed}, save fails {save_fails}"
            );
        }
    }

    #[test]
    fn desktop_only_settings_and_the_wake_switch_do_not_rebuild_the_engine() {
        let old = DesktopConfig::from_json_str("{}").unwrap();
        for (change, rebuilds) in [
            ("{}", false),
            // The runner reopens a newly chosen microphone itself.
            (r#"{"microphone": "USB Mic"}"#, false),
            (r#"{"recordings": {"text": true}}"#, false),
            (r#"{"update_channel": "development"}"#, false),
            (r#"{"history": {"enabled": false}}"#, false),
            (r#"{"look": "neon"}"#, false),
            // Live words move between the overlay and the field per capture at bind.
            (r#"{"live_words": "field"}"#, false),
            (
                r#"{"history": {"limit": 5}, "recordings": {"audio": true}}"#,
                false,
            ),
            (r#"{"history": {"limit": 5}, "look": "neon"}"#, false),
            // The wake switch is a retune: the model stays loaded and the microphone open.
            (r#"{"wake": {"enabled": false}}"#, false),
            (r#"{"wake": {"enabled": false}, "look": "neon"}"#, false),
            (r#"{"wake": {"capture": {"model": "hey_jarvis"}}}"#, true),
            (r#"{"ending_pause": {"paste": 1.0}}"#, true),
            (
                r#"{"wake": {"enabled": false}, "ending_pause": {"paste": 1.0}}"#,
                true,
            ),
            (
                r#"{"history": {"limit": 5}, "ending_pause": {"paste": 1.0}}"#,
                true,
            ),
        ] {
            let new = DesktopConfig::from_json_str(change).unwrap();
            assert_eq!(needs_rebuild(&old, &new), rebuilds, "{change}");
        }
        let with = |prompt: &str| {
            DesktopConfig::from_json_str(&format!(
                r#"{{"writing": {{"url": "http://127.0.0.1:9/v1", "model": "m", "openings": [{{"phrase": "write me an email", "prompt": "{prompt}"}}]}}}}"#
            ))
            .unwrap()
        };
        assert!(
            needs_rebuild(&with("Old."), &with("New.")),
            "changed writing openings"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn the_microphone_is_reopened_when_its_time_comes_unless_a_control_comes_first() {
        let (sender, mut control) = mpsc::unbounded_channel();
        let started = tokio::time::Instant::now();

        let (_input, state) = HoldInput::new();
        let mut key = Presses::new(state);
        let reopen = tokio::time::timeout(
            Duration::from_secs(10),
            next(&mut control, &mut key, Some(Duration::from_secs(2))),
        )
        .await
        .expect("the microphone was never reopened");
        assert!(matches!(reopen, Next::Reopen));
        assert_eq!(started.elapsed(), Duration::from_secs(2));

        sender.send(Control::Quit).unwrap();
        let quit = next(&mut control, &mut key, Some(Duration::from_secs(2))).await;
        assert!(matches!(quit, Next::Control(Some(Control::Quit))));
        assert_eq!(
            started.elapsed(),
            Duration::from_secs(2),
            "a control does not wait"
        );

        let waiting =
            tokio::time::timeout(Duration::from_secs(60), next(&mut control, &mut key, None)).await;
        assert!(
            waiting.is_err(),
            "without a retry only a control ends the wait"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_press_of_the_hold_key_wakes_the_wait_that_refuses_it_but_a_release_does_not() {
        let (_sender, mut control) = mpsc::unbounded_channel();
        let (input, state) = HoldInput::new();
        let mut key = Presses::new(state);
        input.set(true);
        let pressed =
            tokio::time::timeout(Duration::from_secs(60), next(&mut control, &mut key, None)).await;
        assert!(matches!(pressed, Ok(Next::Key)), "a press wakes the wait");
        assert_eq!(key.take().map(|press| press.number), Some(1));
        input.set(true);
        input.set(false);
        let released =
            tokio::time::timeout(Duration::from_secs(60), next(&mut control, &mut key, None)).await;
        assert!(
            matches!(released, Ok(Next::Key)),
            "a release wakes the wait too"
        );
        assert!(key.take().is_none(), "but it is no press to refuse");
    }

    #[tokio::test(start_paused = true)]
    async fn each_press_while_a_delivery_runs_is_refused_once_and_a_repeat_or_earlier_press_is_not()
    {
        let (input, state) = HoldInput::new();
        let mut key = Presses::new(state);
        // Pressed during the capture: the engine's, not a refusal.
        input.set(true);
        key.skip();
        let refused = Cell::new(0);
        let delivery = async {
            input.set(true);
            tokio::task::yield_now().await;
            input.set(false);
            tokio::task::yield_now().await;
            input.set(true);
            input.set(true);
            tokio::task::yield_now().await;
            "delivered"
        };
        // The held key is released first, so the next press is new.
        input.set(false);
        let outcome = while_delivering(delivery, &mut key, |refusal, count| {
            assert_eq!(refusal, Refusal::Delivering);
            refused.set(refused.get() + count);
        })
        .await;
        assert_eq!(outcome, "delivered");
        assert_eq!(refused.get(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn a_press_refused_after_a_rebuild_does_not_dictate_later_but_a_fresh_press_does() {
        use thalvi_desktop::engine::fakes::{FakeCuePlayer, FakeFrames, FakeWake};
        use thalvi_desktop::recognizer::FakeRecognizer;

        LocalSet::new()
            .run_until(async {
                let (out, _status) = watch::channel(Status::Listening);
                let publisher = Publisher::new(out, EndingPauses::default());
                let gate = InputGate::default();
                let (mut frames, _feed) = FakeFrames::new(&gate);
                let (wake, wake_control) = FakeWake::new();
                let (cues, _cue_control) = FakeCuePlayer::new();
                let (recognizer, _server) = FakeRecognizer::new();
                let (input, hold) = HoldInput::new();
                let key = hold.clone();
                let (mut engine, _) = Engine::new(
                    Parts {
                        chat: None,
                        recognizer,
                        wake,
                        cues,
                        gate,
                        hold,
                        http: reqwest::Client::new(),
                        notice: publisher.notice_sink(),
                        status: publisher.status_sink(),
                    },
                    &DesktopConfig::from_json_str("{}").unwrap(),
                    Recorder::disabled(),
                );

                let mut presses = Presses::new(key);
                presses.skip();
                input.set(true);
                assert_eq!(
                    pressed(&mut presses),
                    1,
                    "the press during the rebuild is refused"
                );
                engine.resume_listening(presses);

                let listening =
                    tokio::task::spawn_local(async move { engine.listen(&mut frames).await });
                tokio::time::timeout(Duration::from_secs(5), async {
                    while wake_control.resets() == 0 {
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .unwrap();
                for _ in 0..10 {
                    tokio::task::yield_now().await;
                }
                assert!(
                    !listening.is_finished(),
                    "the refused press must not start a dictation"
                );

                input.set(false);
                input.set(true);
                let trigger = tokio::time::timeout(Duration::from_secs(5), listening)
                    .await
                    .unwrap()
                    .unwrap();
                assert!(
                    matches!(trigger, Ok(WakeTrigger::Key)),
                    "a fresh press dictates"
                );
            })
            .await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_press_and_release_during_a_delivery_is_refused_not_lost() {
        let (input, state) = HoldInput::new();
        let mut key = Presses::new(state);
        key.skip();
        let refused = Cell::new(0);
        let delivery = async {
            // Both land before the delivery wait looks at the key.
            input.set(true);
            input.set(false);
            tokio::task::yield_now().await;
            "delivered"
        };
        while_delivering(delivery, &mut key, |refusal, count| {
            assert_eq!(refusal, Refusal::Delivering);
            refused.set(refused.get() + count);
        })
        .await;
        assert_eq!(refused.get(), 1);
        assert_eq!(key.take_lost(), 0, "it was counted once, not left over");
    }

    #[tokio::test(start_paused = true)]
    async fn a_cancel_that_arrives_as_the_capture_finishes_keeps_its_outcome_from_delivery() {
        let config = DesktopConfig::from_json_str("{}").unwrap();
        for (control, delivered) in [
            (None, true),
            (Some(Control::Apply(Box::new(config))), true),
            (Some(Control::SetListening(true)), true),
            (Some(Control::Cancel), false),
            (Some(Control::SetListening(false)), false),
            (Some(Control::ToggleListening), false),
            (Some(Control::Quit), false),
        ] {
            let label = format!("{control:?}");
            let (sender, mut control_rx) = mpsc::unbounded_channel();
            let mut requests = Requests::default();
            // The capture finishes on its second poll, after the control was sent.
            let finishing = async {
                tokio::task::yield_now().await;
                "accepted"
            };
            let cancel = || assert!(!delivered, "{label}: nothing asked to cancel");
            let driven = drive(finishing, &mut control_rx, cancel, &mut requests);
            let sending = async {
                if let Some(control) = control {
                    sender.send(control).unwrap();
                }
            };
            let (outcome, ()) = tokio::join!(driven, sending);
            assert_eq!(outcome, Some("accepted"), "{label}: the outcome is kept");
            assert_eq!(requests.ended, !delivered, "{label}");
        }
    }

    /// Runs `drive` over a capture that, once running, waits for `release` before it finishes
    /// as accepted: like the engine closing its recognizer after the accepted cue. `during` is
    /// sent once the capture runs, and `release` follows once the first ending control among
    /// them was consumed.
    async fn consumed_while_closing(during: Vec<Control>) -> (Option<&'static str>, Requests) {
        let (sender, mut control) = mpsc::unbounded_channel();
        let (entered_tx, entered) = tokio::sync::oneshot::channel();
        let (consumed_tx, consumed) = tokio::sync::oneshot::channel();
        let (release, released) = tokio::sync::oneshot::channel();
        let consumed_tx = std::sync::Mutex::new(Some(consumed_tx));
        let mut requests = Requests::default();
        let capture = async {
            entered_tx.send(()).unwrap();
            released.await.unwrap();
            "accepted"
        };
        let driven = drive(
            capture,
            &mut control,
            || {
                if let Some(consumed) = consumed_tx.lock().unwrap().take() {
                    consumed.send(()).unwrap();
                }
            },
            &mut requests,
        );
        let ordering = async {
            entered.await.unwrap();
            for message in during {
                sender.send(message).unwrap();
            }
            consumed.await.unwrap();
            release.send(()).unwrap();
            // Disconnecting is a Quit of its own; keep the channel open until `drive` is done.
            sender
        };
        let (outcome, _sender) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(driven, ordering)
        })
        .await
        .expect("the capture never finished");
        (outcome, requests)
    }

    #[tokio::test(start_paused = true)]
    async fn an_ending_control_consumed_before_the_capture_finishes_still_keeps_it_from_the_host() {
        // (what was sent while the capture ran, quit, the latest listening request is off)
        for (during, quit, listening_off) in [
            (vec![Control::Cancel], false, false),
            (vec![Control::SetListening(false)], false, true),
            (vec![Control::ToggleListening], false, true),
            (vec![Control::Quit], true, false),
            // Resuming changes what listening does next, not what became of this capture.
            (
                vec![Control::SetListening(false), Control::SetListening(true)],
                false,
                false,
            ),
            (
                vec![Control::ToggleListening, Control::ToggleListening],
                false,
                false,
            ),
            (
                vec![Control::Cancel, Control::SetListening(false)],
                false,
                true,
            ),
        ] {
            let label = format!("{during:?}");
            let (outcome, requests) = consumed_while_closing(during).await;
            assert_eq!(outcome, Some("accepted"), "{label}: its text is kept");
            assert!(requests.ended, "{label}");
            assert_eq!(requests.quit, quit, "{label}");
            assert_eq!(requests.listening_off, listening_off, "{label}");
        }
    }

    type FieldReads = VecDeque<Result<String, thalvi_desktop::learn::FieldEnd>>;

    /// The reads a watched field will give.
    #[derive(Clone, Default)]
    struct FieldSource(Arc<Mutex<(FieldReads, usize)>>);

    impl FieldSource {
        fn text(&self, text: &str) {
            self.0.lock().unwrap().0.push_back(Ok(text.to_owned()));
        }

        fn end(&self, end: thalvi_desktop::learn::FieldEnd) {
            self.0.lock().unwrap().0.push_back(Err(end));
        }

        fn reads(&self) -> usize {
            self.0.lock().unwrap().1
        }
    }

    /// Holds a fake field until the test releases it, announcing when it was reached.
    struct FieldGate {
        at_probe: bool,
        reached: oneshot::Sender<()>,
        release: std::sync::mpsc::Receiver<()>,
    }

    impl FieldGate {
        fn at(at_probe: bool) -> (Self, oneshot::Receiver<()>, std::sync::mpsc::Sender<()>) {
            let (reached, waiting) = oneshot::channel();
            let (release, released) = std::sync::mpsc::channel();
            (
                Self {
                    at_probe,
                    reached,
                    release: released,
                },
                waiting,
                release,
            )
        }

        fn wait(self) {
            self.reached
                .send(())
                .expect("the test is waiting for the gate");
            self.release
                .recv_timeout(WAIT)
                .expect("the test released the gate");
        }
    }

    struct TestField {
        source: FieldSource,
        gate: Option<FieldGate>,
    }

    impl thalvi_desktop::learn::Field for TestField {
        fn text(&mut self) -> Result<String, thalvi_desktop::learn::FieldEnd> {
            if let Some(gate) = self.gate.take() {
                gate.wait();
            }
            let mut source = self.source.0.lock().unwrap();
            source.1 += 1;
            source.0.pop_front().unwrap_or(Ok(String::new()))
        }
    }

    #[derive(Clone, Default)]
    struct TestProbe {
        source: FieldSource,
        gate: Arc<Mutex<Option<FieldGate>>>,
    }

    impl thalvi_desktop::learn::FieldProbe for TestProbe {
        fn field(
            self: Box<Self>,
            _pasted: &str,
        ) -> Result<Box<dyn thalvi_desktop::learn::Field>, thalvi_desktop::learn::FieldLimit>
        {
            let gate = self.gate.lock().unwrap().take();
            let gate = match gate {
                Some(gate) if gate.at_probe => {
                    gate.wait();
                    None
                }
                other => other,
            };
            Ok(Box::new(TestField {
                source: self.source,
                gate,
            }))
        }
    }

    /// The window and the calls a host saw.
    #[derive(Clone, Default)]
    pub(super) struct TestHost(
        pub(super) Arc<Mutex<Vec<&'static str>>>,
        pub(super) Arc<Mutex<Vec<String>>>,
        Arc<Mutex<Option<TestProbe>>>,
        Arc<Mutex<Option<thalvi_desktop::learn::FieldLimit>>>,
        Arc<Mutex<Option<Arc<dyn FieldDraft>>>>,
    );

    impl TestHost {
        fn called(&self, call: &'static str) {
            self.0.lock().unwrap().push(call);
        }

        fn calls(&self) -> Vec<&'static str> {
            self.0.lock().unwrap().clone()
        }

        fn watching(source: FieldSource) -> Self {
            Self(
                Arc::new(Mutex::new(Vec::new())),
                Arc::new(Mutex::new(Vec::new())),
                Arc::new(Mutex::new(Some(TestProbe {
                    source,
                    gate: Arc::new(Mutex::new(None)),
                }))),
                Arc::new(Mutex::new(None)),
                Arc::new(Mutex::new(None)),
            )
        }

        fn gated(source: FieldSource, gate: FieldGate) -> Self {
            Self(
                Arc::new(Mutex::new(Vec::new())),
                Arc::new(Mutex::new(Vec::new())),
                Arc::new(Mutex::new(Some(TestProbe {
                    source,
                    gate: Arc::new(Mutex::new(Some(gate))),
                }))),
                Arc::new(Mutex::new(None)),
                Arc::new(Mutex::new(None)),
            )
        }

        fn limit(limit: thalvi_desktop::learn::FieldLimit) -> Self {
            let host = Self::default();
            *host.3.lock().unwrap() = Some(limit);
            host
        }
    }

    impl Host for TestHost {
        type Target = String;

        fn copies_only(&self) -> bool {
            false
        }

        fn is_terminal(&self, _: &String) -> bool {
            false
        }

        fn learn_fields(&self, on: bool) -> Result<(), thalvi_desktop::learn::FieldLimit> {
            self.called(if on {
                "learn_fields:true"
            } else {
                "learn_fields:false"
            });
            Ok(())
        }

        fn field_draft(&self, _: &String) -> Result<Arc<dyn FieldDraft>, DraftLimit> {
            self.called("field_draft");
            Ok(self
                .4
                .lock()
                .unwrap()
                .clone()
                .unwrap_or_else(|| Arc::new(TestDraft::default())))
        }

        fn field_words(&self) -> FieldWords {
            FieldWords::Offered { problem: None }
        }

        fn watch_field(
            &self,
            _: &String,
        ) -> Result<Box<dyn thalvi_desktop::learn::FieldProbe>, thalvi_desktop::learn::FieldLimit>
        {
            self.called("watch_field");
            if let Some(limit) = self.3.lock().unwrap().clone() {
                return Err(limit);
            }
            let probe = self.2.lock().unwrap().clone().unwrap_or_default();
            Ok(Box::new(probe))
        }

        fn writing_target(
            &self,
            target: &String,
        ) -> Result<thalvi_desktop::host::WindowApp, thalvi_desktop::host::AppMatchLimit> {
            Ok(thalvi_desktop::host::WindowApp::new(
                target.clone(),
                String::new(),
            ))
        }

        fn overlay_takes_clicks(&self) -> bool {
            false
        }

        fn recent_app(&self) -> Result<Option<WindowApp>, thalvi_desktop::host::AppMatchLimit> {
            Ok(Some(WindowApp::new("Editor", "")))
        }

        fn capture_target(&self) -> Result<String, thalvi_desktop::host::HostError> {
            Ok("Editor".to_owned())
        }

        fn deliver(
            &self,
            _: &String,
            text: &thalvi_desktop::host::PasteText,
            _: bool,
        ) -> Result<thalvi_desktop::host::Delivered, thalvi_desktop::host::HostError> {
            self.called("deliver");
            self.1.lock().unwrap().push(text.as_str().to_owned());
            Ok(thalvi_desktop::host::Delivered::InWindow)
        }

        fn copy(&self, text: &str) -> Result<(), thalvi_desktop::host::HostError> {
            self.called("copy");
            self.1.lock().unwrap().push(text.to_owned());
            Ok(())
        }

        fn paste_keys(&self, on: bool) -> Result<(), thalvi_desktop::host::HostError> {
            self.called(if on {
                "paste_keys:on"
            } else {
                "paste_keys:off"
            });
            Ok(())
        }

        fn paste_keys_switch(&self) -> thalvi_desktop::host::PasteKeys {
            thalvi_desktop::host::PasteKeys::NotOffered
        }

        fn release_keys(&self) -> Result<(), thalvi_desktop::host::HostError> {
            self.called("release_keys");
            Ok(())
        }

        fn take_input_calls(&self) -> Vec<thalvi_desktop::host::InputCall> {
            Vec::new()
        }

        fn restore_clipboard(
            &self,
        ) -> Result<thalvi_desktop::host::Restored, thalvi_desktop::host::HostError> {
            self.called("restore_clipboard");
            Ok(thalvi_desktop::host::Restored::Nothing)
        }

        fn focus_app(
            &self,
            _: &thalvi_desktop::host::App,
        ) -> Result<String, thalvi_desktop::host::HostError> {
            self.called("focus_app");
            Ok("App".to_owned())
        }

        fn open_url(
            &self,
            _: &thalvi_desktop::host::WebUrl,
        ) -> Result<(), thalvi_desktop::host::HostError> {
            self.called("open_url");
            Ok(())
        }

        fn open_folder(&self, _: &std::path::Path) -> Result<(), thalvi_desktop::host::HostError> {
            self.called("open_folder");
            Ok(())
        }
    }

    /// A draft double that records the words it was told to show and commit.
    #[derive(Default)]
    struct TestDraft {
        shown: Mutex<Vec<String>>,
        commits: Mutex<Vec<String>>,
        state: Mutex<DraftState>,
    }

    impl TestDraft {
        fn set_state(&self, state: DraftState) {
            *self.state.lock().unwrap() = state;
        }

        fn shown(&self) -> Vec<String> {
            self.shown.lock().unwrap().clone()
        }

        fn commits(&self) -> Vec<String> {
            self.commits.lock().unwrap().clone()
        }
    }

    impl FieldDraft for TestDraft {
        fn show(&self, text: &str) {
            self.shown.lock().unwrap().push(text.to_owned());
        }

        fn state(&self) -> DraftState {
            *self.state.lock().unwrap()
        }

        fn clear(&self) -> Result<(), HostError> {
            self.set_state(DraftState::Unavailable);
            Ok(())
        }

        fn commit(&self, text: &str) -> Result<(), HostError> {
            self.commits.lock().unwrap().push(text.to_owned());
            self.set_state(DraftState::Unavailable);
            Ok(())
        }
    }

    fn request(route: CaptureRoute, text: &str) -> CaptureOutcome {
        CaptureOutcome::Accepted(thalvi_desktop::capture::CaptureRequest {
            route,
            text: text.to_owned(),
        })
    }

    /// Settles `outcome` as `ended` and returns what the host, the history and the draft saw.
    async fn settled(
        outcome: &CaptureOutcome,
        ended: bool,
        expected_entries: usize,
    ) -> (
        Option<Finished>,
        Vec<&'static str>,
        Vec<thalvi_desktop::history::Entry>,
        Option<thalvi_desktop::draft::DraftView>,
    ) {
        let dir = std::env::temp_dir().join(format!(
            "thalvi-runner-test-{}-{}",
            std::process::id(),
            ended
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let host = TestHost::default();
        let delivery = Delivery::new(host.clone());
        let recorder = Recorder::disabled();
        let history = Arc::new(History::at(dir.join("history.json")));
        let drafts = Arc::new(Drafts::default());
        let config = DesktopConfig::from_json_str("{}").unwrap();
        let bound = delivery.bind(&config, &recorder).await;
        let (_input, state) = HoldInput::new();
        let mut key = Presses::new(state);
        let learning = Arc::new(Learning::default());
        let (watch_enabled, _) = watch::channel(true);
        let mut watch_cancel = None;
        let finished = Settling {
            delivery: &delivery,
            history: &history,
            drafts: &drafts,
            config: &config,
            recorder: &recorder,
            learning: &learning,
            watch_enabled: &watch_enabled,
            watch_cancel: &mut watch_cancel,
        }
        .settle(outcome, None, ended, &bound, &mut key, |_, _| {})
        .await;
        // The history is written on a blocking thread: wait for what it will hold.
        let entries = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let entries = history.list().unwrap();
                if entries.len() >= expected_entries {
                    return entries;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the history entry was never written");
        let _ = std::fs::remove_dir_all(&dir);
        let calls = host.0.lock().unwrap().clone();
        (finished, calls, entries, drafts.view())
    }

    async fn settle_watching(
        host: TestHost,
        config: &str,
        outcome: &CaptureOutcome,
        dir: &std::path::Path,
    ) -> (
        Option<Finished>,
        Arc<History>,
        Arc<Drafts>,
        Arc<Learning>,
        watch::Sender<bool>,
        Option<oneshot::Sender<()>>,
    ) {
        let delivery = Delivery::new(host);
        let config = DesktopConfig::from_json_str(config).unwrap();
        let history = Arc::new(History::at(dir.join("history.json")));
        let drafts = Arc::new(Drafts::default());
        let learning = Arc::new(Learning::default());
        let (enabled, enabled_rx) = watch::channel(true);
        let mut cancel = None;
        let bound = delivery
            .bind(
                &DesktopConfig::from_json_str("{}").unwrap(),
                &Recorder::disabled(),
            )
            .await;
        let (_input, state) = HoldInput::new();
        let mut key = Presses::new(state);
        let finished = Settling {
            delivery: &delivery,
            history: &history,
            drafts: &drafts,
            config: &config,
            recorder: &Recorder::disabled(),
            learning: &learning,
            watch_enabled: &enabled,
            watch_cancel: &mut cancel,
        }
        .settle(outcome, None, false, &bound, &mut key, |_, _| {})
        .await;
        let _ = enabled_rx;
        (finished, history, drafts, learning, enabled, cancel)
    }

    #[tokio::test]
    async fn a_paste_with_learning_on_sets_the_history_and_draft_fixes_and_offers_the_name() {
        let dir =
            std::env::temp_dir().join(format!("thalvi-learning-runner-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let source = FieldSource::default();
        source.text("before Cyber X2 after");
        source.text("before Cybrex2 after");
        source.end(thalvi_desktop::learn::FieldEnd::FocusLeft);
        let host = TestHost::watching(source.clone());
        let (finished, history, drafts, learning, _enabled, _cancel) = settle_watching(
            host.clone(),
            r#"{"stt":{"learn_from_corrections":true}}"#,
            &request(CaptureRoute::Paste, "Cyber X2"),
            &dir,
        )
        .await;
        assert!(finished.expect("a delivered paste").delivered);
        assert!(host.calls().contains(&"watch_field"));

        let view = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let view = learning.view();
                if !view.suggestions.is_empty() {
                    return view;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the field watch ended");
        assert_eq!(view.suggestions[0].word, "Cybrex2");
        assert_eq!(view.suggestions[0].heard, "Cyber X2");

        let entries = history.list().unwrap();
        assert_eq!(entries[0].text, "Cyber X2");
        assert_eq!(
            entries[0].corrected.as_deref(),
            Some("Cybrex2"),
            "the fix is saved before Settings is told to reread History"
        );
        let draft = drafts.view().expect("the draft is shown");
        assert_eq!(draft.original, "Cyber X2");
        assert_eq!(draft.text, "Cybrex2");
        assert_eq!(draft.corrected.as_deref(), Some("Cybrex2"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn turning_the_learning_switch_on_and_off_starts_then_stops_the_field_listener() {
        LocalSet::new()
            .run_until(async {
                let calls = Arc::new(Mutex::new(Vec::new()));
                let recorder = Arc::clone(&calls);
                let script = FedRun::configured(
                    false,
                    false,
                    FedOptions {
                        switches: HostSwitches {
                            learn_fields: Arc::new(move |on| {
                                recorder.lock().unwrap().push(on);
                                Ok(())
                            }),
                            ..FedOptions::default().switches
                        },
                        ..FedOptions::default()
                    },
                );
                let mut on = feed_config();
                on.stt.learn_from_corrections = true;
                script.link.send(Control::Apply(Box::new(on)));
                tokio::time::timeout(WAIT, async {
                    loop {
                        if calls.lock().unwrap().as_slice() == [false, true] {
                            break;
                        }
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .expect("the switch on did not start the listener");

                script.link.send(Control::Apply(Box::new(feed_config())));
                tokio::time::timeout(WAIT, async {
                    loop {
                        if calls.lock().unwrap().as_slice() == [false, true, false] {
                            break;
                        }
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .expect("the switch off did not stop the listener");
                script.stop().await;
            })
            .await;
    }

    #[tokio::test]
    async fn the_paste_keys_switch_reaches_the_host_at_start_and_when_an_applied_config_changes_it()
    {
        LocalSet::new()
            .run_until(async {
                let calls = Arc::new(Mutex::new(Vec::new()));
                let recorder = Arc::clone(&calls);
                let mut config = feed_config();
                config.gnome_paste = true;
                let script = FedRun::configured(
                    false,
                    false,
                    FedOptions {
                        config,
                        switches: HostSwitches {
                            paste_keys: Arc::new(move |on| {
                                recorder.lock().unwrap().push(on);
                                Ok(())
                            }),
                            ..FedOptions::default().switches
                        },
                        ..FedOptions::default()
                    },
                );
                tokio::time::timeout(WAIT, async {
                    loop {
                        if calls.lock().unwrap().as_slice() == [true] {
                            break;
                        }
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .expect("the switch at start did not reach the host");

                script.link.send(Control::Apply(Box::new(feed_config())));
                tokio::time::timeout(WAIT, async {
                    loop {
                        if calls.lock().unwrap().as_slice() == [true, false] {
                            break;
                        }
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .expect("the changed switch did not reach the host");
                script.stop().await;
            })
            .await;
    }

    #[tokio::test]
    async fn a_paste_keys_failure_that_is_not_unsupported_is_logged_and_an_unsupported_one_is_not()
    {
        use tracing_subscriber::fmt::MakeWriter;

        #[derive(Clone)]
        struct LogSink(Arc<Mutex<Vec<String>>>);

        impl std::io::Write for LogSink {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0
                    .lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(buf).into_owned());
                Ok(buf.len())
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        impl<'a> MakeWriter<'a> for LogSink {
            type Writer = LogSink;

            fn make_writer(&'a self) -> LogSink {
                self.clone()
            }
        }

        static LOGS: std::sync::OnceLock<Arc<Mutex<Vec<String>>>> = std::sync::OnceLock::new();
        let logs = LOGS
            .get_or_init(|| {
                let logs = Arc::new(Mutex::new(Vec::new()));
                let sink = LogSink(Arc::clone(&logs));
                let _ = tracing_subscriber::fmt()
                    .with_max_level(tracing::Level::WARN)
                    .with_writer(sink)
                    .without_time()
                    .try_init();
                logs
            })
            .clone();

        LocalSet::new()
            .run_until(async {
                for (error, expected) in [
                    (
                        HostError::NothingTyped("thalvi paste-keys probe".to_owned()),
                        1,
                    ),
                    (
                        HostError::Unsupported("thalvi paste-keys probe".to_owned()),
                        0,
                    ),
                ] {
                    logs.lock().unwrap().clear();
                    let calls = Arc::new(Mutex::new(Vec::new()));
                    let seen = Arc::clone(&calls);
                    let failure = error.clone();
                    let mut config = feed_config();
                    config.gnome_paste = true;
                    let script = FedRun::configured(
                        false,
                        false,
                        FedOptions {
                            config,
                            switches: HostSwitches {
                                paste_keys: Arc::new(move |on| {
                                    seen.lock().unwrap().push(on);
                                    Err(failure.clone())
                                }),
                                ..FedOptions::default().switches
                            },
                            ..FedOptions::default()
                        },
                    );
                    tokio::time::timeout(WAIT, async {
                        loop {
                            if !calls.lock().unwrap().is_empty() {
                                break;
                            }
                            tokio::task::yield_now().await;
                        }
                    })
                    .await
                    .expect("the switch reached the host");
                    script.stop().await;
                    let warned = logs
                        .lock()
                        .unwrap()
                        .iter()
                        .filter(|line| line.contains("The paste-keys switch could not be set"))
                        .count();
                    assert_eq!(warned, expected, "{error}");
                }
            })
            .await;
    }

    #[tokio::test]
    async fn only_a_paste_with_learning_on_arms_a_probe() {
        let dir = std::env::temp_dir().join(format!("thalvi-learning-gate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let cases = [
            (
                "the switch on",
                r#"{"stt":{"learn_from_corrections":true}}"#,
                CaptureRoute::Paste,
                true,
            ),
            ("the switch off", "{}", CaptureRoute::Paste, false),
            (
                "a submit",
                r#"{"stt":{"learn_from_corrections":true}}"#,
                CaptureRoute::Submit,
                false,
            ),
        ];
        for (label, config, route, watches) in cases {
            let host = TestHost::watching(FieldSource::default());
            let (_, _, _, _, _enabled, _cancel) =
                settle_watching(host.clone(), config, &request(route, "cyber x2"), &dir).await;
            assert_eq!(host.calls().contains(&"watch_field"), watches, "{label}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_field_limit_is_kept_for_the_switch() {
        let dir =
            std::env::temp_dir().join(format!("thalvi-learning-limit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let host = TestHost::limit(thalvi_desktop::learn::FieldLimit::NoAccessibility);
        let (_, _, _, learning, _enabled, _cancel) = settle_watching(
            host.clone(),
            r#"{"stt":{"learn_from_corrections":true}}"#,
            &request(CaptureRoute::Paste, "cyber x2"),
            &dir,
        )
        .await;
        let view = learning.view();
        assert_eq!(
            view.limit.as_deref(),
            Some("Thalvi can't reach this desktop's accessibility service."),
            "{view:?}"
        );
        assert_eq!(view.suggestions, Vec::new());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_newer_delivery_stops_the_watch_already_running() {
        let dir =
            std::env::temp_dir().join(format!("thalvi-learning-cancel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let source = FieldSource::default();
        source.text("before cyber x2 after");
        for _ in 0..1000 {
            source.text("before Cybrex2 after");
        }
        let host = TestHost::watching(source.clone());
        let (_, _, _, learning, _enabled, mut cancel) = settle_watching(
            host,
            r#"{"stt":{"learn_from_corrections":true}}"#,
            &request(CaptureRoute::Paste, "cyber x2"),
            &dir,
        )
        .await;
        let mut changed = learning.changed();
        let before = *changed.borrow_and_update();
        // `Runner::capture` calls this before the next delivery is admitted.
        stop_watch(&mut cancel);
        assert!(
            cancel.is_none(),
            "the newer delivery took the old watch's cancel"
        );
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                changed.changed().await.expect("the watch is still alive");
                if *changed.borrow_and_update() > before {
                    return;
                }
            }
        })
        .await
        .expect("the older watch stopped when the newer capture arrived");
        assert!(
            source.reads() < 1000,
            "the watch did not run to its five-minute limit"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A learning watch held at a gate, with the runner and stores its effects are read from.
    struct GatedWatch {
        on: DesktopConfig,
        link: EngineLink,
        runner: Runner<NoticeRig>,
        delivery: Arc<Delivery<TestHost>>,
        history: Arc<History>,
        drafts: Arc<Drafts>,
        learning: Arc<Learning>,
        recorder: Recorder,
        changed: watch::Receiver<u64>,
        waiting: oneshot::Receiver<()>,
        release: std::sync::mpsc::Sender<()>,
    }

    impl GatedWatch {
        fn new(dir: &std::path::Path, at_probe: bool) -> Self {
            let mut on =
                DesktopConfig::from_json_str(r#"{"stt":{"learn_from_corrections":true}}"#).unwrap();
            on.recordings.metrics = true;
            let source = FieldSource::default();
            source.text("before Cyber X2 after");
            source.text("before Cybrex2 after");
            source.end(thalvi_desktop::learn::FieldEnd::FocusLeft);
            let (gate, waiting, release) = FieldGate::at(at_probe);
            let delivery = Arc::new(Delivery::new(TestHost::gated(source, gate)));
            let recorder = Recorder::in_dir(on.recordings, dir.join("metrics")).unwrap();
            let (link, ends, _) = EngineLink::wire(&on, false);
            let history = Arc::new(History::at(dir.join("history.json")));
            let drafts = Arc::new(Drafts::default());
            let learning = Arc::new(Learning::default());
            let changed = learning.changed();
            let mut runner = Runner::new(
                on.clone(),
                Arc::clone(&delivery),
                ends.control,
                ends.publisher,
                ends.level,
                ends.audio,
                Shared {
                    rig: NoticeRig,
                    key: ends.key,
                    quitting: ends.quitting,
                    history: Arc::clone(&history),
                    drafts: Arc::clone(&drafts),
                    feeding: ends.feeding,
                    paused: false,
                    last_writing_window: ends.last_writing_window,
                    learning: Arc::clone(&learning),
                    watch_enabled: ends.watch_enabled,
                    learn_fields: ends.learn_fields,
                    paste_keys: ends.paste_keys,
                },
            );
            runner.set_learning(true);
            Self {
                on,
                link,
                runner,
                delivery,
                history,
                drafts,
                learning,
                recorder,
                changed,
                waiting,
                release,
            }
        }

        async fn apply(&mut self, label: &str, retune: bool) {
            let change = if retune {
                let mut settings = DesktopConfig::from_json_str(
                    r#"{"stt":{"learn_from_corrections":true},"history":{"limit":5}}"#,
                )
                .unwrap();
                settings.recordings.metrics = true;
                settings
            } else {
                let mut off = self.on.clone();
                off.stt.learn_from_corrections = false;
                off
            };
            self.link.send(Control::Apply(Box::new(change)));
            let control = self.runner.control.recv().await.unwrap();
            tokio::time::timeout(WAIT, Box::pin(self.runner.handle(control)))
                .await
                .expect("the runner applied the change without a rebuild");
            assert_eq!(
                self.runner.config.stt.learn_from_corrections, retune,
                "{label}: the switch was applied"
            );
            if !retune {
                let on = self.on.clone();
                self.link.send(Control::Apply(Box::new(on)));
                let control = self.runner.control.recv().await.unwrap();
                tokio::time::timeout(WAIT, Box::pin(self.runner.handle(control)))
                    .await
                    .expect("the runner applied the change without a rebuild");
                assert!(self.runner.config.stt.learn_from_corrections, "{label}");
            }
        }
    }

    #[tokio::test]
    async fn turning_learning_off_and_on_ends_a_blocked_watch_but_a_settings_change_keeps_it() {
        // (label, gate the probe rather than a field read, apply only an unrelated setting)
        let mut observations = Vec::new();
        for (label, at_probe, retune) in [
            ("probe; off then on", true, false),
            ("in-flight read; off then on", false, false),
            ("probe; settings change", true, true),
        ] {
            let dir = std::env::temp_dir().join(format!(
                "thalvi-learning-switch-watch-{}-{at_probe}-{retune}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            let mut watch = GatedWatch::new(&dir, at_probe);
            let bound = watch
                .delivery
                .bind(&watch.runner.config, &watch.recorder)
                .await;
            let outcome = request(CaptureRoute::Paste, "Cyber X2");
            let finished = Settling {
                delivery: &watch.delivery,
                history: &watch.history,
                drafts: &watch.drafts,
                config: &watch.runner.config,
                recorder: &watch.recorder,
                learning: &watch.learning,
                watch_enabled: &watch.runner.watch_enabled,
                watch_cancel: &mut watch.runner.watch_cancel,
            }
            .settle(
                &outcome,
                None,
                false,
                &bound,
                &mut watch.runner.key,
                |_, _| {},
            )
            .await;
            assert!(
                finished.expect("the paste was delivered").delivered,
                "{label}"
            );
            tokio::time::timeout(WAIT, &mut watch.waiting)
                .await
                .expect("the watch reached the gate")
                .expect("the gate is live");

            watch.apply(label, retune).await;

            watch.release.send(()).unwrap();
            tokio::time::timeout(WAIT, watch.changed.changed())
                .await
                .expect("the watch ended")
                .expect("the learning store is live");
            let entry = tokio::time::timeout(WAIT, async {
                loop {
                    if let Some(entry) = watch.history.list().unwrap().into_iter().next() {
                        return entry;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("the paste was stored in History");
            let draft = watch.drafts.view().expect("the draft is shown");
            watch.recorder.finish().await;
            let events = recorded_events(&dir.join("metrics"), Event::FieldWatch);
            assert_eq!(events.len(), 1, "{label}");
            let suggestions: Vec<_> = watch
                .learning
                .view()
                .suggestions
                .into_iter()
                .map(|suggestion| suggestion.word)
                .collect();
            observations.push((
                label,
                retune,
                entry.corrected,
                draft.corrected,
                events[0]["outcome"].as_str().map(str::to_owned),
                suggestions,
            ));
            let _ = std::fs::remove_dir_all(&dir);
        }
        for (label, retune, history, draft, outcome, suggestions) in observations {
            let corrected = retune.then_some("Cybrex2");
            assert_eq!(history.as_deref(), corrected, "{label}: History");
            assert_eq!(draft.as_deref(), corrected, "{label}: the draft");
            assert_eq!(
                outcome.as_deref(),
                Some(if retune { "corrected" } else { "ended:cancel" }),
                "{label}"
            );
            assert_eq!(
                suggestions,
                corrected.into_iter().map(str::to_owned).collect::<Vec<_>>(),
                "{label}"
            );
        }
    }

    #[tokio::test]
    async fn a_capture_with_text_is_kept_once_and_reaches_no_host_when_a_control_ended_it() {
        use thalvi_desktop::draft::DraftOutcome;
        use thalvi_desktop::history::Outcome;

        // (outcome, ended, host calls, history outcome, window, draft outcome)
        type Case = (
            CaptureOutcome,
            bool,
            Vec<&'static str>,
            Outcome,
            Option<&'static str>,
            Option<DraftOutcome>,
        );
        let cases: Vec<Case> = vec![
            (
                request(CaptureRoute::Paste, "hello world"),
                false,
                vec!["deliver"],
                Outcome::Accepted,
                Some("Editor"),
                Some(DraftOutcome::Delivered),
            ),
            (
                request(CaptureRoute::Paste, "hello world"),
                true,
                vec![],
                Outcome::Cancelled,
                Some("Editor"),
                Some(DraftOutcome::Cancelled),
            ),
            (
                request(CaptureRoute::Submit, "hello world"),
                true,
                vec![],
                Outcome::Cancelled,
                Some("Editor"),
                Some(DraftOutcome::Cancelled),
            ),
            // A task's text is a command: kept in the history, never offered as a draft.
            (
                request(CaptureRoute::Task, "open the docs"),
                true,
                vec![],
                Outcome::Cancelled,
                None,
                None,
            ),
            (
                CaptureOutcome::Cancelled {
                    dictated: Some("hello world".to_owned()),
                },
                true,
                vec![],
                Outcome::Cancelled,
                Some("Editor"),
                Some(DraftOutcome::Cancelled),
            ),
            // The clipboard is a host action too: a failed capture's text is not copied.
            (
                CaptureOutcome::Failed {
                    error: thalvi_desktop::engine::CaptureError::MicStopped,
                    recoverable_text: Some("hello world".to_owned()),
                },
                true,
                vec![],
                Outcome::Failed,
                Some("Editor"),
                Some(DraftOutcome::Failed),
            ),
        ];
        for (case, (outcome, ended, calls, history, window, draft)) in cases.into_iter().enumerate()
        {
            let label = format!("case {case}: {outcome:?}, ended {ended}");
            let (finished, seen, entries, view) = settled(&outcome, ended, 1).await;
            assert_eq!(finished.is_some(), !ended, "{label}");
            assert_eq!(seen, calls, "{label}");
            assert_eq!(entries.len(), 1, "{label}");
            assert_eq!(entries[0].outcome, history, "{label}");
            assert_eq!(entries[0].target.as_deref(), window, "{label}");
            assert_eq!(view.as_ref().map(|view| view.outcome), draft, "{label}");
            if let Some(view) = view {
                assert_eq!(view.id, 1, "{label}: offered once");
                assert_eq!(view.original, "hello world", "{label}");
            }
        }
    }

    #[test]
    fn only_a_capture_that_was_not_delivered_fails_as_a_delivery() {
        let finished = |delivered| Finished {
            delivered,
            maybe_partial: false,
            notice: "Done.".to_owned(),
            headline: "Done".to_owned(),
            causes: Vec::new(),
            task_target: None,
            field: None,
        };
        assert_eq!(
            delivered(
                Some(finished(false)),
                Some(CaptureRoute::Paste),
                FailureKind::Delivery
            ),
            Mode::Failed(Failure {
                notice: "Done.".to_owned(),
                headline: "Done".to_owned(),
                causes: Vec::new(),
                kind: FailureKind::Delivery,
            }),
        );
        assert_eq!(
            delivered(
                Some(finished(true)),
                Some(CaptureRoute::Paste),
                FailureKind::Delivery
            ),
            Mode::Done {
                route: CaptureRoute::Paste,
                notice: "Done.".to_owned(),
            },
        );
    }

    #[test]
    fn a_failed_capture_blames_the_recognizer_only_when_it_could_not_take_the_capture() {
        use thalvi_desktop::recognizer::SpeechSource;

        let speech = || SpeechSource::direct("Realtime", "ws://127.0.0.1:9".to_owned());
        let failed = |error| CaptureOutcome::Failed {
            error,
            recoverable_text: None,
        };
        for (case, outcome, expected) in [
            (
                "not ready",
                failed(CaptureError::NotReady {
                    waited: Duration::from_secs(5),
                    speech: speech(),
                }),
                FailureKind::Recognizer,
            ),
            (
                "downloading",
                failed(CaptureError::ModelDownloading {
                    speech: speech(),
                    percent: 40,
                }),
                FailureKind::Recognizer,
            ),
            (
                "microphone",
                failed(CaptureError::MicStopped),
                FailureKind::Delivery,
            ),
            (
                "accepted",
                CaptureOutcome::Cancelled { dictated: None },
                FailureKind::Delivery,
            ),
        ] {
            assert_eq!(undelivered(&outcome), expected, "{case}");
        }
    }

    #[test]
    fn what_the_capture_told_is_kept_beside_the_result_and_not_lost_to_it() {
        let done = Mode::Done {
            route: CaptureRoute::Paste,
            notice: "Delivered.".to_owned(),
        };
        let failure = Failure {
            kind: FailureKind::Delivery,
            notice: "It failed.".to_owned(),
            headline: "Failed".to_owned(),
            causes: Vec::new(),
        };
        let note = || {
            Some(
                "Cleanup failed: the chat model took too long. Used the words as heard.".to_owned(),
            )
        };
        assert_eq!(
            noted(done.clone(), note()),
            Mode::Done {
                route: CaptureRoute::Paste,
                notice: "Cleanup failed: the chat model took too long. Used the words as heard. Delivered."
                    .to_owned(),
            }
        );
        assert_eq!(
            noted(Mode::Failed(failure.clone()), note()),
            Mode::Failed(Failure {
                notice: "Cleanup failed: the chat model took too long. Used the words as heard. It failed."
                    .to_owned(),
                ..failure
            })
        );
        assert_eq!(
            noted(done.clone(), None),
            done,
            "nothing told, nothing added"
        );
        assert_eq!(
            noted(Mode::Idle, note()),
            Mode::Idle,
            "a cancelled capture shows nothing"
        );
    }

    #[test]
    fn presses_that_started_nothing_are_told_without_replacing_the_result() {
        let failure = |notice: &str| Failure {
            kind: FailureKind::Other,
            notice: notice.to_owned(),
            headline: "Nothing was pasted".to_owned(),
            causes: vec!["cause".to_owned()],
        };
        let done = Mode::Done {
            route: CaptureRoute::Paste,
            notice: "Delivered.".to_owned(),
        };
        assert_eq!(
            told(done.clone(), &[]),
            done,
            "nothing ignored, nothing told"
        );
        assert_eq!(
            told(
                done,
                &[Refusal::Delivering, Refusal::Capturing, Refusal::Delivering]
            ),
            Mode::Done {
                route: CaptureRoute::Paste,
                notice: format!(
                    "Delivered. {} {}",
                    Refusal::Delivering.notice(),
                    Refusal::Capturing.notice()
                ),
            },
            "each reason once, the delivery still reported"
        );
        assert_eq!(
            told(Mode::Failed(failure("It failed.")), &[Refusal::TooQuick]),
            Mode::Failed(Failure {
                kind: FailureKind::Other,
                notice: format!("It failed. {}", Refusal::TooQuick.notice()),
                ..failure("")
            }),
        );
        assert_eq!(
            told(Mode::Idle, &[Refusal::Capturing]),
            Mode::Failed(Failure {
                kind: FailureKind::Other,
                notice: Refusal::Capturing.notice().to_owned(),
                headline: "Dictating — key ignored".to_owned(),
                causes: Vec::new(),
            }),
            "a cancelled capture has no result to add to"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn the_latest_listening_request_wins_and_settings_wait_for_the_end() {
        let config = DesktopConfig::from_json_str("{}").unwrap();
        let (outcome, requests, _) = run(
            vec![],
            vec![
                Control::SetListening(false),
                Control::Apply(Box::new(config.clone())),
                Control::SetListening(true),
            ],
        )
        .await;
        assert_eq!(outcome, Some("cancelled"));
        assert!(!requests.listening_off, "the later resume is the request");
        assert_eq!(requests.pending, Some(config));

        let (_, requests, _) = run(
            vec![],
            vec![Control::SetListening(true), Control::SetListening(false)],
        )
        .await;
        assert!(requests.listening_off);
    }

    #[tokio::test(start_paused = true)]
    async fn a_second_toggle_changes_the_intent_without_reviving_a_cancelled_capture() {
        // Both toggles land before the capture starts: nothing starts, and the intent is on again.
        let (outcome, requests, started) = run(
            vec![Control::ToggleListening, Control::ToggleListening],
            vec![],
        )
        .await;
        assert_eq!(outcome, None, "a cancelled capture delivers nothing");
        assert!(!started);
        assert!(
            !requests.listening_off,
            "the second toggle is the latest intent"
        );

        // Both toggles land during the capture: the first cancels it, the second only
        // changes the intent, so the cancelled outcome still is not a delivery to resume.
        let (outcome, requests, started) = run(
            vec![],
            vec![Control::ToggleListening, Control::ToggleListening],
        )
        .await;
        assert_eq!(outcome, Some("cancelled"));
        assert!(started);
        assert!(!requests.listening_off);

        let (outcome, requests, _) = run(vec![], vec![Control::ToggleListening]).await;
        assert_eq!(outcome, Some("cancelled"));
        assert!(requests.listening_off, "one toggle during a capture pauses");
    }

    struct NoticeRig;

    impl Rig for NoticeRig {
        type Recognizer = Chosen;
        type Wake = WakeEngine;
        type Cues = CpalCuePlayer;
        type Input = Microphone;
        type Host = TestHost;

        async fn load(
            &self,
            _: &DesktopConfig,
            _: &InputGate,
            _: &Arc<Publisher>,
        ) -> Result<Loaded<Self>, Failure> {
            std::future::pending().await
        }

        fn input(&self, _: InputGate, _: Option<String>, _: Metrics) -> Microphone {
            panic!("notice controls do not open a microphone")
        }
    }

    #[tokio::test]
    async fn working_hold_keys_clear_the_shown_or_pending_failure_without_ending_a_capture() {
        let config = DesktopConfig::from_json_str("{}").unwrap();
        let (link, ends, _) = EngineLink::wire(&config, false);
        let publisher = ends.publisher;
        publisher.mode(Mode::Idle);
        let mut runner = Runner::new(
            config,
            Arc::new(Delivery::new(TestHost::default())),
            ends.control,
            Arc::clone(&publisher),
            ends.level,
            ends.audio,
            Shared {
                rig: NoticeRig,
                key: ends.key,
                quitting: ends.quitting,
                history: Arc::new(History::at("unused-history")),
                drafts: Arc::new(Drafts::default()),
                feeding: ends.feeding,
                paused: false,
                last_writing_window: ends.last_writing_window,
                learning: ends.learning,
                watch_enabled: ends.watch_enabled,
                learn_fields: ends.learn_fields,
                paste_keys: ends.paste_keys,
            },
        );
        for show in [true, false] {
            Box::pin(runner.handle(Control::HoldKeyFailed("Hyprland refused F9.".to_owned())))
                .await;
            if show {
                runner.open_microphone().await;
                runner.show_hold_problem();
                assert!(
                    matches!(&publisher.view().mode, Mode::Failed(f) if f.headline == "Hold key unavailable")
                );
            }
            link.hold_problems()(HoldReport::Working);
            let control = runner.control.recv().await.unwrap();
            Box::pin(runner.handle(control)).await;
            assert!(
                runner.hold_problem.is_none(),
                "recovery clears a pending hold failure"
            );
            assert_eq!(
                publisher.view().mode,
                Mode::Idle,
                "recovery clears a shown hold failure"
            );
        }
        runner.hold_problem = Some("Hyprland refused F9.".to_owned());
        link.hold_problems()(HoldReport::Working);
        runner.open_microphone().await;
        assert!(
            runner.hold_problem.is_none(),
            "queued recovery clears the earlier pending failure"
        );

        let other = Mode::Failed(Failure {
            kind: FailureKind::Other,
            headline: "Another failure".to_owned(),
            notice: "Keep this.".to_owned(),
            causes: Vec::new(),
        });
        publisher.mode(other.clone());
        Box::pin(runner.handle(Control::HoldKeyFailed("Hyprland refused F9.".to_owned()))).await;
        runner.show_hold_problem();
        assert_eq!(
            publisher.view().mode,
            other,
            "a pending hold warning must wait while another failure is visible"
        );
        Box::pin(runner.handle(Control::HoldKeyWorks)).await;
        assert_eq!(
            publisher.view().mode,
            other,
            "unrelated failures stay visible"
        );

        let mut requests = Requests::default();
        assert!(!requests.take(Some(Control::HoldKeyFailed(
            "Hyprland refused F9.".to_owned()
        ))));
        assert!(
            !requests.take(Some(Control::HoldKeyWorks)),
            "recovery does not end the capture"
        );
        assert!(!requests.ended);
        assert_eq!(
            requests.hold_problem, None,
            "recovery clears a failure pending during capture"
        );
    }

    #[test]
    fn a_refused_hold_key_is_kept_through_a_capture_and_told_in_plain_words() {
        let (sender, mut control) = mpsc::unbounded_channel();
        sender
            .send(Control::HoldKeyFailed(
                "Windows refused the hook.".to_owned(),
            ))
            .unwrap();
        let mut requests = Requests::default();
        assert!(
            !requests.read_queued(&mut control),
            "it does not end a capture"
        );
        assert_eq!(
            requests.hold_problem.as_deref(),
            Some("Windows refused the hook.")
        );
        let failure = hold_failure("Windows refused the hook.".to_owned());
        assert_eq!(
            (failure.notice.as_str(), failure.headline.as_str()),
            ("Windows refused the hook.", "Hold key unavailable")
        );
    }

    #[test]
    fn listening_requests_queued_before_the_microphone_opens_settle_on_the_latest_one() {
        let config = DesktopConfig::from_json_str("{}").unwrap();
        for (listening_off, queued, expected) in [
            (false, vec![Control::ToggleListening], true),
            (
                false,
                vec![Control::ToggleListening, Control::ToggleListening],
                false,
            ),
            (true, vec![Control::ToggleListening], false),
            (
                false,
                vec![Control::SetListening(false), Control::ToggleListening],
                false,
            ),
            (
                false,
                vec![Control::ToggleListening, Control::SetListening(true)],
                false,
            ),
            (true, vec![Control::SetListening(true)], false),
            (
                false,
                vec![Control::SetListening(false), Control::SetListening(false)],
                true,
            ),
            (
                true,
                vec![Control::SetListening(true), Control::SetListening(true)],
                false,
            ),
        ] {
            let label = format!("off={listening_off} {queued:?}");
            let (sender, mut control) = mpsc::unbounded_channel();
            for message in queued {
                sender.send(message).unwrap();
            }
            let mut requests = Requests {
                listening_off,
                ..Requests::default()
            };
            requests.read_queued(&mut control);
            assert_eq!(requests.listening_off, expected, "{label}");
            assert!(!requests.quit, "{label}");
        }

        let (sender, mut control) = mpsc::unbounded_channel();
        sender
            .send(Control::Apply(Box::new(config.clone())))
            .unwrap();
        sender.send(Control::Quit).unwrap();
        let mut requests = Requests::default();
        assert!(requests.read_queued(&mut control), "a queued quit ends it");
        assert!(requests.quit);
        assert_eq!(requests.pending, Some(config));
    }

    #[tokio::test(start_paused = true)]
    async fn a_level_that_arrives_after_the_microphone_closed_or_paused_stays_zero() {
        LocalSet::new()
            .run_until(a_level_forwarding_follows_the_open_microphone())
            .await;
    }

    async fn a_level_forwarding_follows_the_open_microphone() {
        let (state_tx, state) = watch::channel(EngineState::Listening);
        let (engine_level_tx, engine_level) = watch::channel(0.0_f32);
        let (level_tx, mut level) = watch::channel(0.0_f32);
        let (status_tx, _status) = watch::channel(Status::Paused);
        let (audio_tx, audio) = watch::channel(AudioStatus {
            selected: None,
            active: Some("USB Mic".to_owned()),
            paused: false,
            problem: None,
        });
        let following = tokio::task::spawn_local(follow(
            state,
            engine_level,
            Publisher::new(status_tx, EndingPauses::default()),
            Arc::new(level_tx),
            audio,
        ));

        engine_level_tx.send_replace(0.8);
        tokio::time::timeout(Duration::from_secs(5), level.changed())
            .await
            .expect("the level was not forwarded")
            .unwrap();
        assert_eq!(
            *level.borrow(),
            0.8,
            "an open microphone forwards its level"
        );

        // What closing and pausing publish, before any pending engine level arrives.
        audio_tx.send_replace(AudioStatus {
            selected: None,
            active: None,
            paused: true,
            problem: None,
        });
        engine_level_tx.send_replace(0.9);
        tokio::time::timeout(Duration::from_secs(5), level.changed())
            .await
            .expect("the level was not forwarded")
            .unwrap();
        assert_eq!(
            *level.borrow(),
            0.0,
            "a pending level must not restore a paused meter"
        );

        audio_tx.send_replace(AudioStatus {
            selected: None,
            active: None,
            paused: false,
            problem: None,
        });
        engine_level_tx.send_replace(0.7);
        tokio::time::timeout(Duration::from_secs(5), level.changed())
            .await
            .expect("the level was not forwarded")
            .unwrap();
        assert_eq!(
            *level.borrow(),
            0.0,
            "a pending level must not restore a closed meter"
        );

        audio_tx.send_replace(AudioStatus {
            selected: None,
            active: Some("USB Mic".to_owned()),
            paused: false,
            problem: None,
        });
        engine_level_tx.send_replace(0.6);
        tokio::time::timeout(Duration::from_secs(5), level.changed())
            .await
            .expect("the level was not forwarded")
            .unwrap();
        assert_eq!(*level.borrow(), 0.6, "a reopened microphone forwards again");

        drop(state_tx);
        drop(engine_level_tx);
        following.await.unwrap();
    }
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn the_native_input_reports_the_open_microphone_and_closes_it_on_pause() {
        use std::io::Write;

        const TEST: &str =
            "runner::tests::the_native_input_reports_the_open_microphone_and_closes_it_on_pause";
        const CHECKED: &str = "Checked the native input";
        if std::env::var_os("THALVI_PRIVATE_ALSA_TEST").is_some() {
            let microphone =
                Microphone::new(InputGate::default(), None, Recorder::disabled().metrics());
            assert_eq!(Input::active_name(&microphone), None);
            let (mut microphone, frames) = Input::open(microphone).await.unwrap();
            let _frames = frames.unwrap();
            assert_eq!(
                Input::active_name(&microphone),
                Some("Default Audio Device")
            );
            Input::pause(&mut microphone);
            assert_eq!(Input::active_name(&microphone), None);
            assert!(!microphone.is_open());

            Input::select(
                &mut microphone,
                Some("Thalvi test missing input".to_owned()),
            );
            let (_, frames) = Input::open(microphone).await.unwrap();
            assert!(
                frames.is_err(),
                "the unavailable input must not open the default"
            );
            println!("{CHECKED}");
            return;
        }

        // ALSA reads its configuration process-wide, so only the child gets a software input.
        let config = std::env::temp_dir().join(format!("thalvi-alsa-{}.conf", std::process::id()));
        std::fs::File::create_new(&config)
            .unwrap()
            .write_all(b"pcm.!default { type null }\n")
            .unwrap();
        let result = tokio::time::timeout(
            Duration::from_secs(10),
            tokio::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", TEST, "--nocapture"])
                .env("ALSA_CONFIG_PATH", &config)
                .env("THALVI_PRIVATE_ALSA_TEST", "1")
                .kill_on_drop(true)
                .output(),
        )
        .await;
        std::fs::remove_file(config).unwrap();
        let result = result.expect("the native input test finished").unwrap();
        let stdout = String::from_utf8_lossy(&result.stdout);
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(
            result.status.success() && stdout.contains(CHECKED),
            "{stdout}\n{stderr}"
        );
    }

    /// A microphone the test can leave missing, and the fakes the runner listens through.
    struct MicLab {
        opens: Rc<Cell<u32>>,
        missing: Rc<Cell<bool>>,
        /// The open stream, so a test can fail the microphone under the runner.
        feed: Rc<RefCell<Option<thalvi_desktop::engine::fakes::FrameFeed>>>,
        wake: RefCell<Option<thalvi_desktop::engine::fakes::FakeWake>>,
        recognizer: RefCell<Option<thalvi_desktop::recognizer::FakeRecognizer>>,
        cues: RefCell<Option<thalvi_desktop::engine::fakes::FakeCuePlayer>>,
        local: Option<Arc<dyn Preload>>,
        recorder: RefCell<Option<Recorder>>,
        pause_on_rebuild: Option<mpsc::UnboundedSender<Control>>,
        cancel_on_audio_error: Option<mpsc::UnboundedSender<Control>>,
        /// Holds the first open of the microphone until the test sends.
        first_open: Rc<RefCell<Option<oneshot::Receiver<()>>>>,
    }

    struct LabMic {
        gate: InputGate,
        opens: Rc<Cell<u32>>,
        missing: Rc<Cell<bool>>,
        selected: Option<String>,
        active: Option<String>,
        /// Holds the fake stream open; no room audio goes through it.
        feed: Rc<RefCell<Option<thalvi_desktop::engine::fakes::FrameFeed>>>,
        cancel_on_audio_error: Option<mpsc::UnboundedSender<Control>>,
        first_open: Rc<RefCell<Option<oneshot::Receiver<()>>>>,
    }

    impl Rig for MicLab {
        type Recognizer = thalvi_desktop::recognizer::FakeRecognizer;
        type Wake = thalvi_desktop::engine::fakes::FakeWake;
        type Cues = thalvi_desktop::engine::fakes::FakeCuePlayer;
        type Input = LabMic;
        type Host = TestHost;

        fn load(
            &self,
            _: &DesktopConfig,
            _: &InputGate,
            _: &Arc<Publisher>,
        ) -> impl Future<Output = Result<Loaded<Self>, Failure>> {
            use thalvi_desktop::engine::fakes::{FakeCuePlayer, FakeWake};
            use thalvi_desktop::recognizer::FakeRecognizer;

            let (recognizer, wake, cues) = if let Some(first) = self.recognizer.borrow_mut().take()
            {
                (
                    first,
                    self.wake.borrow_mut().take().unwrap(),
                    self.cues.borrow_mut().take().unwrap(),
                )
            } else {
                self.pause_on_rebuild
                    .as_ref()
                    .expect("unexpected rebuild")
                    .send(Control::SetListening(false))
                    .unwrap();
                (
                    FakeRecognizer::new().0,
                    FakeWake::new().0,
                    FakeCuePlayer::new().0,
                )
            };
            std::future::ready(Ok(Loaded {
                recognizer,
                wake,
                cues,
                recorder: self
                    .recorder
                    .borrow_mut()
                    .take()
                    .unwrap_or_else(Recorder::disabled),
                http: reqwest::Client::new(),
                chat: None,
                local: self.local.clone(),
            }))
        }

        fn input(&self, gate: InputGate, selected: Option<String>, _: Metrics) -> LabMic {
            LabMic {
                gate,
                opens: Rc::clone(&self.opens),
                missing: Rc::clone(&self.missing),
                selected,
                active: None,
                feed: Rc::clone(&self.feed),
                cancel_on_audio_error: self.cancel_on_audio_error.clone(),
                first_open: Rc::clone(&self.first_open),
            }
        }
    }

    impl Input for LabMic {
        type Frames = LabFrames;

        fn active_name(&self) -> Option<&str> {
            self.active.as_deref()
        }

        fn select(&mut self, selected: Option<String>) {
            self.selected = selected;
        }

        fn pause(&mut self) {
            self.active = None;
            *self.feed.borrow_mut() = None;
        }

        async fn open(self) -> Result<(Self, Result<Self::Frames, Failure>), Failure> {
            let held = self.first_open.borrow_mut().take();
            if let Some(held) = held {
                held.await.unwrap();
            }
            Ok(self.open_stream())
        }

        fn replace(
            self,
        ) -> impl Future<Output = Result<(Self, Result<Self::Frames, Failure>), Failure>> {
            std::future::ready(Ok(self.open_stream()))
        }
    }

    impl LabMic {
        fn open_stream(mut self) -> (Self, Result<LabFrames, Failure>) {
            self.opens.set(self.opens.get() + 1);
            if self.missing.get() {
                self.active = None;
                *self.feed.borrow_mut() = None;
                return (
                    self,
                    Err(Failure::of(&thalvi_desktop::audio::AudioError::NoDevice)),
                );
            }
            let (frames, feed) = thalvi_desktop::engine::fakes::FakeFrames::new(&self.gate);
            self.active = Some(
                self.selected
                    .clone()
                    .unwrap_or_else(|| "Test microphone".to_owned()),
            );
            *self.feed.borrow_mut() = Some(feed);
            let frames = LabFrames {
                frames,
                cancel_on_audio_error: self.cancel_on_audio_error.clone(),
            };
            (self, Ok(frames))
        }
    }

    struct LabFrames {
        frames: thalvi_desktop::engine::fakes::FakeFrames,
        cancel_on_audio_error: Option<mpsc::UnboundedSender<Control>>,
    }

    impl FrameSource for LabFrames {
        async fn next(
            &mut self,
        ) -> Result<thalvi_desktop::frame::Queued, thalvi_desktop::audio::AudioError> {
            let next = self.frames.next().await;
            if next.is_err()
                && let Some(control) = self.cancel_on_audio_error.take()
            {
                control.send(Control::Cancel).unwrap();
            }
            next
        }
    }

    fn spoken_clip() -> Clip {
        use thalvi_desktop::frame::FRAME_SAMPLES;
        let mut frames = Vec::new();
        for n in 0..8 {
            let mut frame = [0_i16; FRAME_SAMPLES];
            if n < 8 {
                for (i, sample) in frame.iter_mut().enumerate() {
                    let phase = (n * FRAME_SAMPLES + i) % 114;
                    let slope = if phase < 28 {
                        i32::try_from(phase).unwrap() * 80
                    } else if phase < 57 {
                        i32::try_from(57 - phase).unwrap() * 80
                    } else if phase < 85 {
                        -i32::try_from(phase - 57).unwrap() * 80
                    } else {
                        -i32::try_from(114 - phase).unwrap() * 80
                    };
                    *sample = i16::try_from(slope).unwrap();
                }
            }
            frames.push(frame);
        }
        Clip::from_frames(frames)
    }

    fn feed_config() -> DesktopConfig {
        DesktopConfig::from_json_str(r#"{"ending_pause":{"paste":0},"history":{"enabled":false}}"#)
            .unwrap()
    }

    struct FedRun {
        link: EngineLink,
        running: tokio::task::JoinHandle<()>,
        wake: thalvi_desktop::engine::fakes::WakeControl,
        server: thalvi_desktop::recognizer::FakeControl,
        opens: Rc<Cell<u32>>,
        feed: Rc<RefCell<Option<thalvi_desktop::engine::fakes::FrameFeed>>>,
        host_calls: Arc<Mutex<Vec<&'static str>>>,
        texts: Arc<Mutex<Vec<String>>>,
        draft: Arc<Mutex<Option<Arc<dyn FieldDraft>>>>,
        status: watch::Receiver<Status>,
        audio: watch::Receiver<AudioStatus>,
        feeding: watch::Receiver<bool>,
    }

    struct FedOptions {
        config: DesktopConfig,
        history: Arc<History>,
        recorder: Recorder,
        local: Option<Arc<dyn Preload>>,
        pause_on_rebuild: bool,
        cancel_on_audio_error: bool,
        first_open: Option<oneshot::Receiver<()>>,
        announcer: Option<Arc<dyn StatusAnnouncer>>,
        switches: HostSwitches,
    }

    impl Default for FedOptions {
        fn default() -> Self {
            Self {
                config: feed_config(),
                history: Arc::new(History::at("unused-scripted-feed")),
                recorder: Recorder::disabled(),
                local: None,
                pause_on_rebuild: false,
                cancel_on_audio_error: false,
                first_open: None,
                announcer: None,
                switches: HostSwitches {
                    learn_fields: Arc::new(|_| Ok(())),
                    paste_keys: Arc::new(|_| Ok(())),
                },
            }
        }
    }

    impl FedRun {
        fn start(missing: bool, paused: bool) -> Self {
            Self::configured(missing, paused, FedOptions::default())
        }

        fn configured(missing: bool, paused: bool, options: FedOptions) -> Self {
            use thalvi_desktop::cues::Cue;
            use thalvi_desktop::engine::fakes::{FakeCuePlayer, FakeWake};
            use thalvi_desktop::recognizer::FakeRecognizer;

            let (wake_detector, wake) = FakeWake::new();
            let (recognizer, server) = FakeRecognizer::new();
            let (cues, cue_control) = FakeCuePlayer::new();
            for cue in [
                Cue::Wake,
                Cue::Provisional,
                Cue::Accepted,
                Cue::Cancelled,
                Cue::Error,
            ] {
                cue_control.set_length(cue, Duration::ZERO);
            }
            let opens = Rc::new(Cell::new(0));
            let feed = Rc::new(RefCell::new(None));
            let (link, ends, _) = EngineLink::wire_with(
                &options.config,
                paused,
                options.announcer,
                Arc::new(Learning::default()),
                options.switches,
            );
            let lab = MicLab {
                opens: Rc::clone(&opens),
                missing: Rc::new(Cell::new(missing)),
                feed: Rc::clone(&feed),
                wake: RefCell::new(Some(wake_detector)),
                recognizer: RefCell::new(Some(recognizer)),
                cues: RefCell::new(Some(cues)),
                local: options.local,
                recorder: RefCell::new(Some(options.recorder)),
                pause_on_rebuild: options.pause_on_rebuild.then(|| link.control.clone()),
                cancel_on_audio_error: options.cancel_on_audio_error.then(|| link.control.clone()),
                first_open: Rc::new(RefCell::new(options.first_open)),
            };
            let host_calls = Arc::new(Mutex::new(Vec::new()));
            let texts = Arc::new(Mutex::new(Vec::new()));
            let draft = Arc::new(Mutex::new(None));
            let host = TestHost(
                Arc::clone(&host_calls),
                Arc::clone(&texts),
                Arc::new(Mutex::new(None)),
                Arc::new(Mutex::new(None)),
                Arc::clone(&draft),
            );
            let status = link.status_updates();
            let audio = link.audio_updates();
            let feeding = link.feeding_updates();
            let running = tokio::task::spawn_local(ends.run(
                options.config,
                paused,
                lab,
                Arc::new(Delivery::new(host)),
                options.history,
                Arc::new(Drafts::default()),
            ));
            Self {
                link,
                running,
                wake,
                server,
                opens,
                feed,
                host_calls,
                texts,
                draft,
                status,
                audio,
                feeding,
            }
        }

        /// Fails the open microphone's stream, as a device unplugged while listening.
        fn fail_microphone(&self, error: thalvi_desktop::audio::AudioError) {
            self.feed
                .borrow()
                .as_ref()
                .expect("the microphone was not open")
                .fail(error);
        }

        fn missing_mic(&self) -> bool {
            matches!(
                &*self.status.borrow(),
                Status::Failed { notice, .. } if notice.contains("No microphone was found")
            )
        }

        fn pasted(&self) -> Vec<String> {
            self.texts.lock().unwrap().clone()
        }

        async fn checkpoint(&self) {
            let (reply, done) = oneshot::channel();
            self.link.send(Control::RestartIfIdle(Restart::new(
                |_| Err("Observation only.".to_owned()),
                reply,
            )));
            let stopped = tokio::time::timeout(WAIT, done)
                .await
                .expect("the runner did not answer the checkpoint")
                .unwrap();
            assert!(matches!(stopped, Stop::Busy | Stop::Refused(_)));
        }

        async fn stop(self) {
            self.link.send(Control::Quit);
            tokio::time::timeout(WAIT, self.running)
                .await
                .expect("the runner did not stop after quit")
                .unwrap();
        }
    }

    async fn yield_until(what: &str, mut done: impl FnMut() -> bool) {
        for _ in 0..200 {
            if done() {
                return;
            }
            tokio::task::yield_now().await;
        }
        panic!("{what}");
    }

    /// Lets the paused clock run until `done`, failing after 6.4 s of it; the clock holds still
    /// while a host call runs on the blocking pool, so a slow thread cannot use up the budget.
    async fn pump_until(what: &str, mut done: impl FnMut() -> bool) {
        tokio::time::timeout(Duration::from_millis(6_400), async {
            while !done() {
                tokio::time::sleep(Duration::from_millis(80)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{what}"));
    }

    /// A rig whose wake model loads only once `cached` says its file is there, recording every
    /// model a build was asked to load.
    struct WakeLab {
        opens: Rc<Cell<u32>>,
        cached: Rc<Cell<bool>>,
        loaded: Rc<RefCell<Vec<thalvi_desktop::wake::HeadModel>>>,
    }

    impl Rig for WakeLab {
        type Recognizer = thalvi_desktop::recognizer::FakeRecognizer;
        type Wake = thalvi_desktop::engine::fakes::FakeWake;
        type Cues = thalvi_desktop::engine::fakes::FakeCuePlayer;
        type Input = LabMic;
        type Host = TestHost;

        fn load(
            &self,
            config: &DesktopConfig,
            _: &InputGate,
            _: &Arc<Publisher>,
        ) -> impl Future<Output = Result<Loaded<Self>, Failure>> {
            use thalvi_desktop::wake::HeadModel;

            let head = config.wake.capture().model.clone();
            self.loaded.borrow_mut().push(head.clone());
            if head == HeadModel::Catalog(CatalogHead::HeyMycroft) && !self.cached.get() {
                return std::future::ready(Err(Failure::of(
                    &thalvi_desktop::wake::WakeError::Load {
                        model: "Hey Mycroft".to_owned(),
                        reason: "the model is not downloaded".to_owned(),
                    },
                )));
            }
            let (wake, _) = thalvi_desktop::engine::fakes::FakeWake::new();
            let (recognizer, _) = thalvi_desktop::recognizer::FakeRecognizer::new();
            let (cues, _) = thalvi_desktop::engine::fakes::FakeCuePlayer::new();
            std::future::ready(Ok(Loaded {
                recognizer,
                wake,
                cues,
                recorder: Recorder::disabled(),
                http: reqwest::Client::new(),
                chat: None,
                local: None,
            }))
        }

        fn input(&self, gate: InputGate, selected: Option<String>, _: Metrics) -> LabMic {
            LabMic {
                gate,
                opens: Rc::clone(&self.opens),
                missing: Rc::new(Cell::new(false)),
                selected,
                active: None,
                feed: Rc::new(RefCell::new(None)),
                cancel_on_audio_error: None,
                first_open: Rc::new(RefCell::new(None)),
            }
        }
    }

    async fn status_until(
        status: &mut watch::Receiver<Status>,
        what: &str,
        mut wanted: impl FnMut(&Status) -> bool,
    ) {
        tokio::time::timeout(WAIT, status.wait_for(|shown| wanted(shown)))
            .await
            .unwrap_or_else(|_| panic!("{what}"))
            .unwrap_or_else(|_| panic!("the runner stopped before {what}"));
    }

    #[tokio::test]
    async fn lowering_the_history_limit_trims_saved_dictations_without_another_capture() {
        LocalSet::new()
            .run_until(async {
                let dir = std::env::temp_dir()
                    .join(format!("thalvi-runner-history-{}", std::process::id()));
                let history = Arc::new(History::at(dir.join("history.json")));
                let config = DesktopConfig::from_json_str("{}").unwrap();
                for words in ["old dictation", "new dictation"] {
                    let capture = Capture::of(
                        &CaptureOutcome::Cancelled {
                            dictated: Some(words.to_owned()),
                        },
                        None,
                        None,
                    )
                    .unwrap();
                    history.record(config.history, capture).unwrap();
                }
                let script = FedRun::configured(
                    false,
                    false,
                    FedOptions {
                        config,
                        history: Arc::clone(&history),
                        ..FedOptions::default()
                    },
                );
                let limited = DesktopConfig::from_json_str(r#"{"history":{"limit":1}}"#).unwrap();
                script.link.send(Control::Apply(Box::new(limited)));
                let remaining = tokio::time::timeout(WAIT, async {
                    loop {
                        let entries = history.list().unwrap();
                        if entries.len() == 1 {
                            break entries;
                        }
                        tokio::task::yield_now().await;
                    }
                })
                .await;
                script.stop().await;
                std::fs::remove_dir_all(dir).unwrap();
                assert_eq!(
                    remaining.expect("lowering the history limit did not trim the saved history")
                        [0]
                    .text,
                    "new dictation"
                );
            })
            .await;
    }

    #[tokio::test]
    async fn a_wake_head_downloaded_after_a_failed_load_takes_over_without_a_restart() {
        use thalvi_desktop::wake::HeadModel;

        LocalSet::new()
            .run_until(async {
                let dir =
                    std::env::temp_dir().join(format!("thalvi-wake-retry-{}", std::process::id()));
                let _ = std::fs::remove_dir_all(&dir);
                std::fs::create_dir_all(&dir).unwrap();
                let running = DesktopConfig::from_json_str(
                    r#"{"wake":{"capture":{"model":"hey_thalvi"}},"history":{"enabled":false}}"#,
                )
                .unwrap();
                let selected = DesktopConfig::from_json_str(
                    r#"{"wake":{"capture":{"model":"hey_mycroft"}},"history":{"enabled":false}}"#,
                )
                .unwrap();
                let cached = Rc::new(Cell::new(false));
                let loaded = Rc::new(RefCell::new(Vec::new()));
                let lab = WakeLab {
                    opens: Rc::new(Cell::new(0)),
                    cached: Rc::clone(&cached),
                    loaded: Rc::clone(&loaded),
                };
                let (link, ends, _) = EngineLink::wire(&running, false);
                let mut status = link.status_updates();
                let saves = crate::app::SyncedConfig::new(
                    crate::settings::Store::new(Some(dir.join("desktop.json"))).unwrap(),
                    selected.clone(),
                );
                let engine = tokio::task::spawn_local(ends.run(
                    running,
                    false,
                    lab,
                    Arc::new(Delivery::new(TestHost::default())),
                    Arc::new(History::at("unused-wake-retry")),
                    Arc::new(Drafts::default()),
                ));
                status_until(&mut status, "listening starts", |shown| {
                    matches!(shown, Status::Listening)
                })
                .await;

                link.send(Control::Apply(Box::new(selected)));
                status_until(&mut status, "the wake load fails", |shown| {
                    matches!(
                        shown,
                        Status::Failed { headline, .. } if *headline == "Wake model can't be loaded"
                    )
                })
                .await;

                cached.set(true);
                saves.wake_head_downloaded(CatalogHead::HeyMycroft, |config| {
                    link.send(Control::Apply(Box::new(config.clone())));
                });
                status_until(&mut status, "the retried wake load listens", |shown| {
                    matches!(shown, Status::Listening)
                })
                .await;

                let used = loaded.borrow().last().cloned();
                let shown = link.status();
                link.send(Control::Quit);
                engine.await.unwrap();
                let _ = std::fs::remove_dir_all(&dir);

                assert_eq!(
                    used,
                    Some(HeadModel::Catalog(CatalogHead::HeyMycroft)),
                    "the downloaded head is in use"
                );
                assert_eq!(shown, Status::Listening, "the failed load is cleared");
            })
            .await;
    }

    async fn feed_result(mut ended: oneshot::Receiver<FeedEnd>) -> FeedEnd {
        for _ in 0..50 {
            match ended.try_recv() {
                Ok(end) => return end,
                Err(oneshot::error::TryRecvError::Empty) => {}
                Err(oneshot::error::TryRecvError::Closed) => return FeedEnd::Cancelled,
            }
            tokio::task::yield_now().await;
        }
        panic!("the feed did not finish");
    }

    /// `Ok` once a file is playing. `Err` is how a feed that never started ended.
    async fn feed_started(
        ended: &mut oneshot::Receiver<FeedEnd>,
        feeding: &watch::Receiver<bool>,
    ) -> Result<(), FeedEnd> {
        for _ in 0..50 {
            if *feeding.borrow() {
                return Ok(());
            }
            match ended.try_recv() {
                Ok(end) => return Err(end),
                Err(oneshot::error::TryRecvError::Empty) => {}
                Err(oneshot::error::TryRecvError::Closed) => return Err(FeedEnd::Cancelled),
            }
            tokio::task::yield_now().await;
        }
        panic!("the feed neither started nor finished");
    }

    async fn capture_started(script: &mut FedRun) {
        tokio::time::timeout(
            Duration::from_secs(3),
            script
                .status
                .wait_for(|status| matches!(status, Status::Capturing { .. })),
        )
        .await
        .expect("the file never started a capture")
        .expect("the runner stopped");
        assert!(
            *script.feeding.borrow(),
            "capture did not start during the file"
        );
    }

    async fn deliver(script: &mut FedRun) {
        use thalvi_desktop::recognizer::RecognizerEvent;
        use thalvi_desktop::wake::WakeEvent;

        let prior_pastes = script.pasted().len();
        script.server.ready();
        script.wake.fire(WakeEvent::Capture);
        let (feed, mut ended) = Feed::new(spoken_clip());
        script.link.send(Control::Feed(feed));
        feed_started(&mut ended, &script.feeding)
            .await
            .unwrap_or_else(|end| panic!("the file was refused: {end:?}"));
        capture_started(script).await;
        script
            .server
            .emit(Ok(RecognizerEvent::Final("Hello paste that".to_owned())));
        pump_until("the file was not delivered", || {
            script.pasted().len() > prior_pastes
        })
        .await;
        pump_until("the file did not finish", || {
            matches!(
                ended.try_recv(),
                Ok(FeedEnd::Played) | Err(oneshot::error::TryRecvError::Closed)
            )
        })
        .await;
    }

    async fn pasted_twice(mut script: FedRun, mut ended: oneshot::Receiver<FeedEnd>, label: &str) {
        script
            .server
            .emit(Ok(thalvi_desktop::recognizer::RecognizerEvent::Final(
                "Hello paste that".to_owned(),
            )));
        pump_until(&format!("{label}: nothing was pasted"), || {
            script.pasted() == ["Hello"]
        })
        .await;
        pump_until(
            &format!("{label}: the microphone error did not return"),
            || script.missing_mic() && !*script.feeding.borrow(),
        )
        .await;
        assert!(script.audio.borrow().active.is_none(), "{label}");
        assert!(
            matches!(ended.try_recv(), Ok(FeedEnd::Played)),
            "{label}: {:?}",
            ended.try_recv()
        );
        // The same path accepts another file once the first has released.
        script.server.connect_again();
        deliver(&mut script).await;
        assert_eq!(script.pasted(), ["Hello", "Hello"], "{label}");
        pump_until(
            &format!("{label}: the microphone error did not return"),
            || script.missing_mic() && !*script.feeding.borrow(),
        )
        .await;
        assert!(script.audio.borrow().active.is_none(), "{label}");
        let opens = script.opens.get();
        tokio::time::advance(Duration::from_secs(1)).await;
        yield_until(&format!("{label}: the microphone was not retried"), || {
            script.opens.get() > opens
        })
        .await;
        assert_eq!(script.opens.get(), opens + 1, "{label}");
        script.stop().await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_fed_hold_announces_finishing_once_at_release_then_where_the_words_went() {
        use thalvi_desktop::recognizer::RecognizerEvent;

        use crate::announcement::tests::Spoken;

        for buffered in [true, false] {
            LocalSet::new()
                .run_until(async {
                    let spoken = Spoken::default();
                    let mut script = FedRun::configured(
                        false,
                        false,
                        FedOptions {
                            announcer: Some(Arc::new(spoken.clone())),
                            ..FedOptions::default()
                        },
                    );
                    yield_until("listening never started", || {
                        matches!(&*script.status.borrow(), Status::Listening)
                    })
                    .await;
                    script.server.ready();
                    if buffered {
                        script.server.buffer_audio();
                    } else {
                        script.server.flushes_on_end();
                    }
                    let (feed, mut ended) = Feed::new(spoken_clip());
                    script.link.send(Control::Feed(feed));
                    feed_started(&mut ended, &script.feeding)
                        .await
                        .unwrap_or_else(|end| panic!("the file was refused: {end:?}"));
                    let key = script.link.hold_input();
                    key.set(true);
                    capture_started(&mut script).await;
                    assert!(
                        spoken.said().is_empty(),
                        "a screen reader spoke during the capture: {:?}",
                        spoken.said()
                    );
                    // The words are recognized the moment the key comes up: delivery follows at once.
                    // Step the paused clock so the fed clip's three voice frames all arrive.
                    for _ in 0..8 {
                        tokio::time::advance(Duration::from_millis(80)).await;
                        tokio::task::yield_now().await;
                    }
                    key.set(false);
                    script
                        .server
                        .emit(Ok(RecognizerEvent::Final("Hello".to_owned())));
                    if !buffered {
                        script.server.emit(Ok(RecognizerEvent::Ended));
                    }
                    pump_until("the hold was not pasted", || script.pasted() == ["Hello"]).await;
                    status_until(&mut script.status, "the delivery was not shown", |status| {
                        matches!(status, Status::Done { .. })
                    })
                    .await;
                    assert_eq!(
                        spoken.said(),
                        ["Finishing", "Sent to Editor"],
                        "buffered: {buffered}"
                    );
                    script.stop().await;
                })
                .await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_cancelled_capture_with_a_field_draft_drops_the_draft_without_committing_or_pasting()
    {
        use thalvi_desktop::recognizer::RecognizerEvent;
        use thalvi_desktop::wake::WakeEvent;

        LocalSet::new()
            .run_until(async {
                let draft = Arc::new(TestDraft::default());
                let weak = Arc::downgrade(&draft);
                let mut script = FedRun::configured(
                    false,
                    false,
                    FedOptions {
                        config: DesktopConfig::from_json_str(
                            r#"{"ending_pause":{"paste":0},"history":{"enabled":false},"live_words":"field"}"#,
                        )
                        .unwrap(),
                        ..FedOptions::default()
                    },
                );
                *script.draft.lock().unwrap() = Some(Arc::clone(&draft) as Arc<dyn FieldDraft>);
                yield_until("listening never started", || {
                    matches!(&*script.status.borrow(), Status::Listening)
                })
                .await;
                script.server.ready();
                script.wake.fire(WakeEvent::Capture);
                let (feed, mut ended) = Feed::new(spoken_clip());
                script.link.send(Control::Feed(feed));
                feed_started(&mut ended, &script.feeding)
                    .await
                    .unwrap_or_else(|end| panic!("the file was refused: {end:?}"));
                capture_started(&mut script).await;
                assert!(
                    script.host_calls.lock().unwrap().contains(&"field_draft"),
                    "live words in the field opened a draft at bind"
                );
                assert!(
                    matches!(
                        &*script.status.borrow(),
                        Status::Capturing { words_in_field: true, .. }
                    ),
                    "the first capturing frame is already pill-only while the draft opens"
                );
                // The host's own slot is scaffolding, not a production handle.
                *script.draft.lock().unwrap() = None;
                draft.set_state(DraftState::Showing);
                script
                    .server
                    .emit(Ok(RecognizerEvent::Partial("hello".to_owned())));
                pump_until("the partial never reached the field", || {
                    draft.shown().iter().any(|words| words.contains("hello"))
                })
                .await;
                assert!(
                    matches!(
                        &*script.status.borrow(),
                        Status::Capturing { words_in_field: true, .. }
                    ),
                    "the words are in the field, so the overlay does not repeat them"
                );

                script.link.send(Control::Cancel);
                status_until(&mut script.status, "the capture never ended", |status| {
                    matches!(status, Status::Listening)
                })
                .await;
                assert_eq!(draft.commits(), Vec::<String>::new(), "a cancelled capture never commits");
                assert!(
                    !script.host_calls.lock().unwrap().contains(&"deliver"),
                    "nothing was pasted: {:?}",
                    script.host_calls.lock().unwrap()
                );
                assert!(script.pasted().is_empty(), "nothing was delivered at all");
                pump_until("the capture kept a draft handle after it ended", || {
                    Arc::strong_count(&draft) == 1
                })
                .await;
                drop(draft);
                assert!(
                    weak.upgrade().is_none(),
                    "dropping the last handle ends the draft, which clears the field"
                );
                script.stop().await;
            })
            .await;
    }

    /// Starts a file's capture and fails it with a recognizer that cannot keep up.
    async fn cant_keep_up(script: &mut FedRun, model: &str) {
        use thalvi_desktop::recognizer::RecognizerError;
        use thalvi_desktop::wake::WakeEvent;

        script.server.ready();
        script.wake.fire(WakeEvent::Capture);
        let (feed, mut ended) = Feed::new(spoken_clip());
        script.link.send(Control::Feed(feed));
        feed_started(&mut ended, &script.feeding)
            .await
            .unwrap_or_else(|end| panic!("the file was refused: {end:?}"));
        capture_started(script).await;
        script.server.emit(Err(RecognizerError::Behind {
            model: model.to_owned(),
            lag: Duration::from_secs(4),
        }));
        pump_until("the cant-keep-up failure did not show", || {
            matches!(&*script.status.borrow(), Status::Failed { .. })
        })
        .await;
        pump_until("the failed file did not finish", || {
            !*script.feeding.borrow()
        })
        .await;
    }

    /// The status as the UI and `ctl state` read it.
    fn status_json(script: &FedRun) -> Value {
        serde_json::to_value(&*script.status.borrow()).expect("the status serializes")
    }

    /// What the user does after a model that cannot keep up offers a lighter one.
    #[derive(Clone, Copy, Debug)]
    enum AfterOffer {
        NextCapture,
        Dismiss,
        SwitchFails,
    }

    #[tokio::test(start_paused = true)]
    async fn a_nemotron_that_cannot_keep_up_offers_parakeet_until_a_capture_succeeds_or_the_notice_is_dismissed()
     {
        for after in [
            AfterOffer::NextCapture,
            AfterOffer::Dismiss,
            AfterOffer::SwitchFails,
        ] {
            LocalSet::new()
                .run_until(async {
                    let mut script = FedRun::start(false, false);
                    yield_until("listening did not start", || {
                        matches!(&*script.status.borrow(), Status::Listening)
                    })
                    .await;
                    cant_keep_up(&mut script, "Nemotron Streaming").await;
                    let failed = status_json(&script);
                    assert_eq!(
                        failed["offer"],
                        json!({"name": "parakeet_tdt_v3", "title": "Parakeet TDT v3"}),
                        "{after:?}: the offer names the lighter model: {failed}"
                    );
                    assert_eq!(
                        failed["notice"],
                        json!("This computer can't keep up with Nemotron Streaming. Nothing was delivered."),
                        "{after:?}: a model with a lighter one is offered without the server hint"
                    );
                    match after {
                        AfterOffer::NextCapture => {
                            script.server.connect_again();
                            deliver(&mut script).await;
                            let delivered = status_json(&script);
                            assert!(
                                delivered["offer"].is_null(),
                                "a later capture that succeeds takes the offer away: {delivered}"
                            );
                        }
                        AfterOffer::Dismiss => {
                            script.link.send(Control::DismissError);
                            status_until(
                                &mut script.status,
                                "the offer stayed after dismiss",
                                |shown| matches!(shown, Status::Failed { offer: None, .. }),
                            )
                            .await;
                            let dismissed = status_json(&script);
                            assert_eq!(dismissed["notice"], failed["notice"], "the failure stays");
                            assert!(
                                dismissed["offer"].is_null(),
                                "the offer is gone: {dismissed}"
                            );
                        }
                        AfterOffer::SwitchFails => {
                            let notice = "Could not download the speech model. Check the internet connection and try again.";
                            script.link.send(Control::OfferFailed(notice.to_owned()));
                            status_until(&mut script.status, "the switch failure did not show", |shown| {
                                matches!(shown, Status::Failed { notice: shown_notice, .. } if shown_notice == notice)
                            })
                            .await;
                            let switch_failed = status_json(&script);
                            assert_eq!(switch_failed["notice"], json!(notice));
                            assert_eq!(
                                switch_failed["offer"]["name"],
                                json!("parakeet_tdt_v3"),
                                "the offer stays so the switch can be tried again: {switch_failed}"
                            );
                        }
                    }
                    script.stop().await;
                })
                .await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_parakeet_that_cannot_keep_up_offers_nothing_and_points_to_a_server_recognizer() {
        LocalSet::new()
            .run_until(async {
                let config = DesktopConfig::from_json_str(
                    r#"{"stt":{"entries":[{"kind":"on_device","id":"dev","name":"On this computer","active":true,"model":"parakeet_tdt_v3"}]},"history":{"enabled":false},"ending_pause":{"paste":0}}"#,
                )
                .unwrap();
                let mut script = FedRun::configured(
                    false,
                    false,
                    FedOptions {
                        config,
                        ..FedOptions::default()
                    },
                );
                yield_until("listening did not start", || {
                    matches!(&*script.status.borrow(), Status::Listening)
                })
                .await;
                cant_keep_up(&mut script, "Parakeet TDT v3").await;
                let failed = status_json(&script);
                script.stop().await;
                assert!(failed["offer"].is_null(), "no lighter model is offered: {failed}");
                assert_eq!(
                    failed["notice"],
                    json!("This computer can't keep up with Parakeet TDT v3. Nothing was delivered. Pick a server recognizer in Settings → Recognition."),
                    "the notice says where to go next"
                );
            })
            .await;
    }

    #[derive(Clone, Copy)]
    enum FeedStop {
        Deliver,
        Cancel,
        Pause,
        Quit,
    }

    #[tokio::test(start_paused = true)]
    async fn scripted_feed_reaches_delivery_without_a_microphone_unless_it_is_stopped() {
        for stop in [
            FeedStop::Deliver,
            FeedStop::Cancel,
            FeedStop::Pause,
            FeedStop::Quit,
        ] {
            let label = match stop {
                FeedStop::Deliver => "deliver",
                FeedStop::Cancel => "cancel",
                FeedStop::Pause => "pause",
                FeedStop::Quit => "quit",
            };
            LocalSet::new()
                .run_until(async {
                    let mut script = FedRun::start(true, false);
                    yield_until("the missing microphone was not reported", || {
                        script.missing_mic()
                    })
                    .await;
                    assert_eq!(script.opens.get(), 1, "{label}");
                    assert!(script.audio.borrow().active.is_none(), "{label}");
                    let (feed, mut ended) = Feed::new(spoken_clip());
                    script.wake.fire(thalvi_desktop::wake::WakeEvent::Capture);
                    script.server.ready();
                    script.link.send(Control::Feed(feed));
                    feed_started(&mut ended, &script.feeding)
                        .await
                        .unwrap_or_else(|end| panic!("{label}: the file was refused: {end:?}"));
                    assert_eq!(
                        script.opens.get(),
                        1,
                        "{label}: a feed must not reopen the microphone"
                    );
                    assert!(script.audio.borrow().active.is_none(), "{label}");
                    capture_started(&mut script).await;
                    match stop {
                        FeedStop::Deliver => pasted_twice(script, ended, label).await,
                        FeedStop::Cancel => {
                            script.link.send(Control::Cancel);
                            let end = tokio::time::timeout(Duration::from_secs(3), ended)
                                .await
                                .expect("cancel: the file kept playing")
                                .expect("cancel: the file lost its reply");
                            assert_eq!(end, FeedEnd::Cancelled, "{label}");
                            assert!(script.pasted().is_empty(), "{label}");
                            pump_until(
                                &format!("{label}: the microphone error did not return"),
                                || script.missing_mic(),
                            )
                            .await;
                            script.stop().await;
                        }
                        FeedStop::Pause => {
                            script.link.send(Control::SetListening(false));
                            pump_until(&format!("{label}: listening stayed on"), || {
                                matches!(&*script.status.borrow(), Status::Paused)
                            })
                            .await;
                            assert!(
                                matches!(ended.try_recv(), Ok(FeedEnd::Cancelled)),
                                "{label}"
                            );
                            assert!(script.pasted().is_empty(), "{label}");
                            assert!(script.audio.borrow().paused, "{label}");
                            assert!(script.audio.borrow().active.is_none(), "{label}");
                            script.stop().await;
                        }
                        FeedStop::Quit => {
                            let texts = Arc::clone(&script.texts);
                            script.link.send(Control::Quit);
                            script.running.await.unwrap();
                            yield_until(&format!("{label}: the file was delivered"), || {
                                matches!(
                                    ended.try_recv(),
                                    Ok(FeedEnd::Cancelled)
                                        | Err(oneshot::error::TryRecvError::Closed)
                                )
                            })
                            .await;
                            assert!(texts.lock().unwrap().is_empty(), "{label}");
                        }
                    }
                })
                .await;
        }
    }

    #[derive(Clone, Copy)]
    enum KeptFeed {
        Paused,
        KeyName,
        Retry,
        Connected,
    }

    async fn deliver_with_microphone(mut script: FedRun) {
        deliver(&mut script).await;
        assert_eq!(script.pasted(), ["Hello"]);
        status_until(
            &mut script.status,
            "the paste was not reported as delivered",
            |status| matches!(status, Status::Done { route, .. } if *route == CaptureRoute::Paste),
        )
        .await;
        assert_eq!(
            script.audio.borrow().active.as_deref(),
            Some("Test microphone")
        );
        assert_eq!(script.opens.get(), 1);
        script.stop().await;
    }

    #[tokio::test(start_paused = true)]
    async fn scripted_feed_keeps_pause_keys_retry_and_a_connected_microphone() {
        for case in [
            KeptFeed::Paused,
            KeptFeed::KeyName,
            KeptFeed::Retry,
            KeptFeed::Connected,
        ] {
            let label = match case {
                KeptFeed::Paused => "paused",
                KeptFeed::KeyName => "hold key",
                KeptFeed::Retry => "retry",
                KeptFeed::Connected => "connected",
            };
            LocalSet::new()
                .run_until(async {
                    let missing = !matches!(case, KeptFeed::Connected);
                    let script = FedRun::start(missing, false);
                    if missing {
                        yield_until(
                            &format!("{label}: the missing microphone was not reported"),
                            || script.missing_mic(),
                        )
                        .await;
                        assert!(script.audio.borrow().active.is_none(), "{label}");
                    } else {
                        yield_until(&format!("{label}: listening never started"), || {
                            matches!(&*script.status.borrow(), Status::Listening)
                        })
                        .await;
                        assert_eq!(
                            script.audio.borrow().active.as_deref(),
                            Some("Test microphone"),
                            "{label}"
                        );
                    }
                    match case {
                        KeptFeed::Paused => {
                            script.link.send(Control::SetListening(false));
                            yield_until("listening was not paused", || {
                                matches!(&*script.status.borrow(), Status::Paused)
                            })
                            .await;
                            let (feed, ended) = Feed::new(spoken_clip());
                            script.link.send(Control::Feed(feed));
                            let end = feed_result(ended).await;
                            assert_eq!(
                                end,
                                FeedEnd::Refused("Thalvi is not listening."),
                                "{label}"
                            );
                            assert!(script.pasted().is_empty(), "{label}");
                            assert!(script.audio.borrow().active.is_none(), "{label}");
                            script.stop().await;
                        }
                        KeptFeed::KeyName => {
                            let key = script.link.hold_input();
                            key.set(true);
                            key.set(false);
                            yield_until("the press was not taken", || script.opens.get() == 1)
                                .await;
                            for _ in 0..20 {
                                tokio::task::yield_now().await;
                            }
                            assert!(script.missing_mic(), "{label}");
                            assert!(script.pasted().is_empty(), "{label}");
                            assert_eq!(script.opens.get(), 1, "{label}");
                            script.stop().await;
                        }
                        KeptFeed::Retry => {
                            for (attempt, before_retry_ms) in
                                [(1, 999), (2, 1_999), (3, 4_999), (4, 4_999)]
                            {
                                assert_eq!(script.opens.get(), attempt, "{label}");
                                tokio::time::advance(Duration::from_millis(before_retry_ms)).await;
                                for _ in 0..20 {
                                    tokio::task::yield_now().await;
                                }
                                assert_eq!(script.opens.get(), attempt, "{label}: retried early");
                                tokio::time::advance(Duration::from_millis(1)).await;
                                yield_until("the microphone was not retried on schedule", || {
                                    script.opens.get() == attempt + 1
                                })
                                .await;
                                assert!(script.missing_mic(), "{label}");
                                assert!(script.audio.borrow().active.is_none(), "{label}");
                            }
                            script.stop().await;
                        }
                        KeptFeed::Connected => deliver_with_microphone(script).await,
                    }
                })
                .await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn startup_keeps_the_saved_pause_and_leaves_the_microphone_closed() {
        LocalSet::new()
            .run_until(async {
                let mut script = FedRun::start(false, true);
                {
                    let settled = tokio::time::timeout(
                        Duration::from_secs(3),
                        script.status.wait_for(|status| {
                            matches!(status, Status::Paused | Status::Listening)
                        }),
                    )
                    .await
                    .expect("the runner did not finish starting")
                    .expect("the runner stopped");
                    assert!(matches!(&*settled, Status::Paused));
                }
                assert_eq!(script.opens.get(), 0);
                assert!(script.audio.borrow().paused);
                script.stop().await;
            })
            .await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_rebuild_shows_loading_until_it_is_applied_unless_paused() {
        let config = |paste: u32, microphone: Option<&str>| DesktopConfig {
            microphone: microphone.map(str::to_owned),
            ..DesktopConfig::from_json_str(&format!(
                r#"{{"ending_pause":{{"paste":{paste}}},"history":{{"enabled":false}}}}"#
            ))
            .unwrap()
        };
        // An unannounced rebuild is one the runner finds itself, after an earlier one failed.
        for (paused, announced, pastes, microphone) in [
            (false, true, &[1, 2][..], None),
            (true, true, &[1, 2][..], None),
            (false, false, &[1][..], Some("USB Mic")),
        ] {
            let case = format!("paused {paused}, announced {announced}, microphone {microphone:?}");
            LocalSet::new()
                .run_until(async {
                    let (load_entered_tx, load_entered) = oneshot::channel();
                    let (load_release, load_release_rx) = oneshot::channel();
                    let (replace_entered_tx, replace_entered) = oneshot::channel();
                    let (replace_release, replace_release_rx) = oneshot::channel();
                    let lab = SwitchLab {
                        recognizers: RefCell::new(
                            (0..3)
                                .map(|_| thalvi_desktop::recognizer::FakeRecognizer::new().0)
                                .collect(),
                        ),
                        load_gate: RefCell::new(Some((load_entered_tx, load_release_rx))),
                        open_gate: RefCell::new(None),
                        replace_gate: RefCell::new(Some((replace_entered_tx, replace_release_rx))),
                        loads: Cell::new(0),
                    };
                    let (link, ends, _) = EngineLink::wire(&config(0, None), paused);
                    let mut status = link.status_updates();
                    let running = tokio::task::spawn_local(ends.run(
                        config(0, None),
                        paused,
                        lab,
                        Arc::new(Delivery::new(TestHost::default())),
                        Arc::new(History::at("unused-rebuild-history")),
                        Arc::new(Drafts::default()),
                    ));
                    let settled = if paused {
                        Status::Paused
                    } else {
                        Status::Listening
                    };
                    wait_status(&mut status, &case, |s| *s == settled).await;

                    for &paste in pastes {
                        if announced {
                            link.begin_rebuild();
                        }
                        link.send(Control::Apply(Box::new(config(paste, microphone))));
                    }
                    tokio::time::timeout(Duration::from_secs(5), load_entered)
                        .await
                        .unwrap()
                        .unwrap();
                    assert_eq!(
                        matches!(link.status(), Status::Loading { .. }),
                        !paused,
                        "{case}: while building"
                    );
                    load_release.send(()).unwrap();
                    if microphone.is_some() {
                        tokio::time::timeout(Duration::from_secs(5), replace_entered)
                            .await
                            .unwrap()
                            .unwrap();
                        assert!(
                            matches!(link.status(), Status::Loading { .. }),
                            "{case}: while the chosen microphone opens"
                        );
                        replace_release.send(()).unwrap();
                    }
                    pump_until(&format!("{case}: the rebuilds did not end"), || {
                        link.status() == settled && !link.publisher.view().rebuilding
                    })
                    .await;

                    link.send(Control::Quit);
                    running.await.unwrap();
                })
                .await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn quitting_while_a_rebuild_builds_leaves_its_chosen_microphone_unopened() {
        LocalSet::new()
            .run_until(async {
                let (load_entered_tx, load_entered) = oneshot::channel();
                let (load_release, load_release_rx) = oneshot::channel::<()>();
                let lab = SwitchLab {
                    recognizers: RefCell::new(
                        (0..2)
                            .map(|_| thalvi_desktop::recognizer::FakeRecognizer::new().0)
                            .collect(),
                    ),
                    load_gate: RefCell::new(Some((load_entered_tx, load_release_rx))),
                    open_gate: RefCell::new(None),
                    replace_gate: RefCell::new(None),
                    loads: Cell::new(0),
                };
                let (link, ends, _) = EngineLink::wire(&feed_config(), false);
                let mut status = link.status_updates();
                let running = tokio::task::spawn_local(ends.run(
                    feed_config(),
                    false,
                    lab,
                    Arc::new(Delivery::new(TestHost::default())),
                    Arc::new(History::at("unused-quit-rebuild-history")),
                    Arc::new(Drafts::default()),
                ));
                wait_status(&mut status, "the runner started", |s| {
                    *s == Status::Listening
                })
                .await;

                link.begin_rebuild();
                link.send(Control::Apply(Box::new(DesktopConfig {
                    microphone: Some("USB Mic".to_owned()),
                    ..DesktopConfig::from_json_str(
                        r#"{"ending_pause":{"paste":1},"history":{"enabled":false}}"#,
                    )
                    .unwrap()
                })));
                tokio::time::timeout(Duration::from_secs(5), load_entered)
                    .await
                    .unwrap()
                    .unwrap();
                link.stop();
                tokio::time::timeout(Duration::from_secs(5), running)
                    .await
                    .expect("quitting ends the runner while the rebuild still builds")
                    .unwrap();
                assert_eq!(
                    link.audio().selected,
                    None,
                    "quitting dropped the rebuild and its microphone"
                );
                drop(load_release);
            })
            .await;
    }

    #[tokio::test(start_paused = true)]
    async fn pausing_while_rebuilding_with_a_missing_microphone_keeps_the_key_refusal_visible() {
        LocalSet::new()
            .run_until(async {
                let mut script = FedRun::configured(
                    true,
                    false,
                    FedOptions {
                        pause_on_rebuild: true,
                        ..FedOptions::default()
                    },
                );
                yield_until("the missing microphone was not reported", || {
                    script.missing_mic()
                })
                .await;
                script.link.send(Control::Apply(Box::new(
                    DesktopConfig::from_json_str(r#"{"cues":{"wake":false}}"#).unwrap(),
                )));
                status_until(
                    &mut script.status,
                    "the rebuild did not pause listening",
                    |status| matches!(status, Status::Paused),
                )
                .await;
                let key = script.link.hold_input();
                key.set(true);
                status_until(
                    &mut script.status,
                    "the paused key press was not refused",
                    |status| {
                        matches!(
                            status,
                            Status::Failed {
                                headline, ..
                            } if headline == "Paused — key ignored"
                        )
                    },
                )
                .await;
                script.status.borrow_and_update();
                assert!(
                    tokio::time::timeout(Duration::from_secs(6), script.status.changed())
                        .await
                        .is_err(),
                    "the scheduled microphone retry cleared the pause refusal"
                );
                assert_eq!(script.opens.get(), 1);
                key.set(false);
                script.stop().await;
            })
            .await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_press_while_paused_records_the_refusal() {
        LocalSet::new()
            .run_until(async {
                let (dir, mut script) = recorded_run("refusal", true, feed_config(), false);
                status_until(&mut script.status, "the runner did not pause", |status| {
                    matches!(status, Status::Paused)
                })
                .await;
                let key = script.link.hold_input();
                key.set(true);
                status_until(
                    &mut script.status,
                    "the paused press was not refused",
                    |status| {
                        matches!(
                            status,
                            Status::Failed {
                                headline, ..
                            } if headline == "Paused — key ignored"
                        )
                    },
                )
                .await;
                key.set(false);
                script.stop().await;
                let metrics = recorded_events(&dir, Event::HoldStart);
                assert_eq!(metrics.len(), 1, "one hold refusal must be recorded");
                assert_eq!(metrics[0]["outcome"], "refused");
                assert_eq!(metrics[0]["reason"], "paused");
                assert_eq!(metrics[0]["count"], 1);
            })
            .await;
    }

    fn recorded_run(
        name: &str,
        paused: bool,
        mut config: DesktopConfig,
        cancel_on_audio_error: bool,
    ) -> (PathBuf, FedRun) {
        let dir = std::env::temp_dir().join(format!("thalvi-runner-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        config.recordings.metrics = true;
        let recorder = Recorder::in_dir(config.recordings, &dir).unwrap();
        let script = FedRun::configured(
            false,
            paused,
            FedOptions {
                config,
                recorder,
                cancel_on_audio_error,
                ..FedOptions::default()
            },
        );
        (dir, script)
    }

    fn recorded_events(dir: &std::path::Path, event: Event) -> Vec<Value> {
        let log = std::fs::read_to_string(dir.join("metrics.jsonl")).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        log.lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|line| line["event"] == event.name())
            .collect()
    }

    #[tokio::test(start_paused = true)]
    async fn startup_honors_a_queued_quit_before_opening_the_microphone() {
        LocalSet::new()
            .run_until(async {
                let script = FedRun::start(false, false);
                script.link.send(Control::Quit);
                tokio::time::timeout(Duration::from_secs(3), script.running)
                    .await
                    .expect("the runner ignored the queued quit")
                    .unwrap();
                assert_eq!(script.opens.get(), 0);
            })
            .await;
    }

    #[tokio::test(start_paused = true)]
    async fn the_runner_reports_an_overlay_failure_and_clears_it_on_recovery() {
        LocalSet::new()
            .run_until(async {
                let script = FedRun::start(false, false);
                yield_until("listening did not start", || {
                    matches!(&*script.status.borrow(), Status::Listening)
                })
                .await;
                let overlay_failure = || Failure {
                    kind: FailureKind::Other,
                    headline: "Status overlay unavailable".to_owned(),
                    notice: "The overlay surface closed.".to_owned(),
                    causes: Vec::new(),
                };
                script.link.send(Control::Overlay(Some(overlay_failure())));
                yield_until("the overlay failure was not reported", || {
                    matches!(
                        &*script.status.borrow(),
                        Status::Failed { notice, .. } if notice == "The overlay surface closed."
                    )
                })
                .await;
                script.link.send(Control::Overlay(None));
                yield_until("the overlay failure stayed after recovery", || {
                    matches!(&*script.status.borrow(), Status::Listening)
                })
                .await;
                script
                    .link
                    .send(Control::HoldKeyFailed("Hold key refused.".to_owned()));
                yield_until("the hold-key failure was not reported", || {
                    matches!(
                        &*script.status.borrow(),
                        Status::Failed { notice, .. } if notice == "Hold key refused."
                    )
                })
                .await;
                script.link.send(Control::Overlay(Some(overlay_failure())));
                script.link.send(Control::Overlay(None));
                script.checkpoint().await;
                assert!(
                    matches!(
                        &*script.status.borrow(),
                        Status::Failed { notice, .. } if notice == "Hold key refused."
                    ),
                    "overlay recovery must leave the unrelated failure visible"
                );
                script.link.send(Control::HoldKeyWorks);
                yield_until("the overlay failure replaced the hold-key failure", || {
                    matches!(&*script.status.borrow(), Status::Listening)
                })
                .await;
                script.stop().await;
            })
            .await;
    }

    #[tokio::test(start_paused = true)]
    async fn startup_shows_the_speech_model_download_before_the_first_capture() {
        LocalSet::new()
            .run_until(async {
                let (release, gate) = oneshot::channel();
                let local = LocalRecognizer::new(
                    Scripted {
                        gate: std::sync::Mutex::new(Some(gate)),
                        fails: false,
                    },
                    "test",
                    "test",
                    Recorder::disabled().metrics(),
                );
                let mut script = FedRun::configured(
                    false,
                    false,
                    FedOptions {
                        local: Some(Arc::new(local)),
                        ..FedOptions::default()
                    },
                );
                let notice = load_notice(Step::Fetching(gpu_files()));
                status_until(&mut script.status, "the download was not shown at startup", |status| {
                    matches!(status, Status::Loading { notice: shown, downloading: true } if *shown == notice)
                })
                .await;
                release.send(()).unwrap();
                status_until(&mut script.status, "listening was not shown after loading", |status| {
                    matches!(status, Status::Listening)
                })
                .await;
                script.stop().await;
            })
            .await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_model_load_shows_whenever_the_microphone_opens_until_the_model_loads() {
        for (case, dictation_loads, resumed) in [
            ("still failed", false, true),
            ("loaded by a dictation", true, false),
        ] {
            LocalSet::new()
                .run_until(async {
                    let (open, first_open) = oneshot::channel();
                    let local = Arc::new(LocalRecognizer::new(
                        FailsOnce(std::sync::atomic::AtomicBool::new(true)),
                        "test",
                        "test",
                        Recorder::disabled().metrics(),
                    ));
                    let mut script = FedRun::configured(
                        false,
                        false,
                        FedOptions {
                            local: Some(Arc::clone(&local) as Arc<dyn Preload>),
                            first_open: Some(first_open),
                            ..FedOptions::default()
                        },
                    );
                    let load_failed = |status: &Status| {
                        matches!(status, Status::Failed { notice, .. }
                            if notice.starts_with("Could not download the speech model."))
                    };
                    status_until(
                        &mut script.status,
                        "the model load did not fail",
                        |status| matches!(status, Status::Failed { .. }),
                    )
                    .await;
                    open.send(()).unwrap();
                    script.checkpoint().await;
                    assert_eq!(script.opens.get(), 1, "{case}: the microphone opened");
                    assert!(
                        load_failed(&script.status.borrow()),
                        "{case}: opened: {:?}",
                        *script.status.borrow()
                    );
                    if dictation_loads {
                        local.load().await.unwrap();
                    }
                    script.link.send(Control::SetListening(false));
                    status_until(&mut script.status, "listening did not pause", |status| {
                        matches!(status, Status::Paused)
                    })
                    .await;
                    script.link.send(Control::SetListening(true));
                    status_until(&mut script.status, "listening did not resume", |status| {
                        !matches!(status, Status::Paused | Status::Starting { .. })
                    })
                    .await;
                    script.checkpoint().await;
                    assert_eq!(
                        load_failed(&script.status.borrow()),
                        resumed,
                        "{case}: resumed: {:?}",
                        *script.status.borrow()
                    );
                    script.stop().await;
                })
                .await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_finished_download_of_the_active_speech_model_recovers_from_a_load_failure() {
        LocalSet::new()
            .run_until(async {
                let local = LocalRecognizer::new(
                    FailsOnce(std::sync::atomic::AtomicBool::new(true)),
                    "test",
                    "test",
                    Recorder::disabled().metrics(),
                );
                let mut script = FedRun::configured(
                    false,
                    false,
                    FedOptions {
                        local: Some(Arc::new(local)),
                        ..FedOptions::default()
                    },
                );
                status_until(
                    &mut script.status,
                    "the first model load did not fail",
                    |status| {
                        matches!(status, Status::Failed { notice, .. }
                        if notice.starts_with("Could not download the speech model."))
                    },
                )
                .await;
                script
                    .link
                    .send(Control::ReloadSpeechModel(ListedSpeech::Catalog(
                        CatalogSpeech::ALL[1],
                    )));
                script.checkpoint().await;
                assert!(matches!(&*script.status.borrow(), Status::Failed { .. }));

                script
                    .link
                    .send(Control::ReloadSpeechModel(ListedSpeech::Catalog(
                        CatalogSpeech::ALL[0],
                    )));
                status_until(
                    &mut script.status,
                    "the active speech model download did not recover listening",
                    |status| matches!(status, Status::Listening),
                )
                .await;
                script.stop().await;
            })
            .await;
    }

    #[tokio::test(start_paused = true)]
    async fn changed_settings_publish_the_selected_microphone() {
        LocalSet::new()
            .run_until(async {
                let script = FedRun::start(false, false);
                script.link.send(Control::Apply(Box::new(feed_config())));
                yield_until("listening did not start", || {
                    matches!(&*script.status.borrow(), Status::Listening)
                })
                .await;
                assert_eq!(
                    script.audio.borrow().active.as_deref(),
                    Some("Test microphone")
                );
                let neon = DesktopConfig {
                    look: thalvi_desktop::config::Look::Neon,
                    ..feed_config()
                };
                script.link.send(Control::Apply(Box::new(neon.clone())));
                script.link.send(Control::Apply(Box::new(DesktopConfig {
                    microphone: Some("USB Mic".to_owned()),
                    ..neon
                })));
                yield_until("the microphone selection was not applied", || {
                    script.audio.borrow().selected.as_deref() == Some("USB Mic")
                })
                .await;
                assert_eq!(script.audio.borrow().active.as_deref(), Some("USB Mic"));
                assert_eq!(
                    script.opens.get(),
                    2,
                    "a retune leaves the open microphone alone"
                );
                script.stop().await;
            })
            .await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_microphone_that_stops_while_listening_is_closed_and_reported_not_taken_for_a_clip() {
        use thalvi_desktop::recognizer::RecognizerEvent;
        use thalvi_desktop::wake::WakeEvent;

        LocalSet::new()
            .run_until(async {
                let mut script = FedRun::start(false, false);
                yield_until("listening never started", || {
                    matches!(&*script.status.borrow(), Status::Listening)
                })
                .await;
                assert_eq!(
                    script.audio.borrow().active.as_deref(),
                    Some("Test microphone")
                );
                script.fail_microphone(thalvi_desktop::audio::AudioError::DeviceLost);
                pump_until("the microphone failure was not reported", || {
                    matches!(
                        &*script.status.borrow(),
                        Status::Failed { notice, .. }
                            if notice == "The microphone was disconnected. Capture stopped without delivery."
                    )
                })
                .await;
                assert!(
                    script.audio.borrow().active.is_none(),
                    "a microphone that stopped was left open"
                );
                pump_until("the microphone was not reopened", || {
                    script.opens.get() == 2
                })
                .await;
                pump_until("the reopened microphone did not listen again", || {
                    matches!(&*script.status.borrow(), Status::Listening)
                })
                .await;
                assert_eq!(
                    script.audio.borrow().active.as_deref(),
                    Some("Test microphone"),
                    "the reopened microphone is the active one"
                );

                script.server.connect_again();
                script.server.ready();
                script.wake.fire(WakeEvent::Capture);
                let mut heard = [0_i16; thalvi_desktop::frame::FRAME_SAMPLES];
                heard[1] = 1_500;
                script
                    .feed
                    .borrow()
                    .as_ref()
                    .expect("the reopened microphone has no frames")
                    .send(heard);
                pump_until("the capture did not start", || {
                    matches!(&*script.status.borrow(), Status::Capturing { .. })
                })
                .await;
                script
                    .server
                    .emit(Ok(RecognizerEvent::Final("so far".to_owned())));
                script.fail_microphone(thalvi_desktop::audio::AudioError::DeviceLost);
                pump_until("the microphone failure during a capture did not show", || {
                    matches!(
                        &*script.status.borrow(),
                        Status::Failed { notice, .. }
                            if notice == "The microphone was disconnected. What you said so far is on the clipboard."
                    )
                })
                .await;
                assert_eq!(script.pasted(), ["so far"]);
                assert_eq!(*script.host_calls.lock().unwrap(), ["copy"]);
                script.stop().await;
            })
            .await;
    }

    struct SwitchMic {
        gate: InputGate,
        opened: bool,
        held: Option<thalvi_desktop::engine::fakes::FrameFeed>,
        entered: Option<oneshot::Sender<()>>,
        release: Option<oneshot::Receiver<()>>,
        replacing: Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>,
    }

    impl Input for SwitchMic {
        type Frames = thalvi_desktop::engine::fakes::FakeFrames;

        fn active_name(&self) -> Option<&str> {
            self.opened.then_some("Test microphone")
        }

        fn select(&mut self, _: Option<String>) {}

        fn pause(&mut self) {
            self.opened = false;
            self.held = None;
        }

        async fn open(mut self) -> Result<(Self, Result<Self::Frames, Failure>), Failure> {
            if let Some(entered) = self.entered.take() {
                let _ = entered.send(());
            }
            if let Some(release) = self.release.take() {
                let _ = release.await;
            }
            let (frames, feed) = thalvi_desktop::engine::fakes::FakeFrames::new(&self.gate);
            self.opened = true;
            self.held = Some(feed);
            Ok((self, Ok(frames)))
        }

        async fn replace(mut self) -> Result<(Self, Result<Self::Frames, Failure>), Failure> {
            if let Some((entered, release)) = self.replacing.take() {
                let _ = entered.send(());
                let _ = release.await;
            }
            self.open().await
        }
    }

    struct SwitchLab {
        recognizers:
            RefCell<std::collections::VecDeque<thalvi_desktop::recognizer::FakeRecognizer>>,
        load_gate: RefCell<Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>>,
        open_gate: RefCell<Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>>,
        replace_gate: RefCell<Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>>,
        loads: Cell<u32>,
    }

    impl Rig for SwitchLab {
        type Recognizer = thalvi_desktop::recognizer::FakeRecognizer;
        type Wake = thalvi_desktop::engine::fakes::FakeWake;
        type Cues = thalvi_desktop::engine::fakes::FakeCuePlayer;
        type Input = SwitchMic;
        type Host = TestHost;

        async fn load(
            &self,
            _: &DesktopConfig,
            _: &InputGate,
            _: &Arc<Publisher>,
        ) -> Result<Loaded<Self>, Failure> {
            use thalvi_desktop::cues::Cue;
            use thalvi_desktop::engine::fakes::{FakeCuePlayer, FakeWake};

            let load_number = self.loads.get() + 1;
            self.loads.set(load_number);
            let gate = (load_number == 2)
                .then(|| self.load_gate.borrow_mut().take())
                .flatten();
            if let Some((entered, release)) = gate {
                let _ = entered.send(());
                let _ = release.await;
            }
            let recognizer = self.recognizers.borrow_mut().pop_front().unwrap();
            let (wake, _) = FakeWake::new();
            let (cues, cue_control) = FakeCuePlayer::new();
            for cue in [
                Cue::Wake,
                Cue::Provisional,
                Cue::Accepted,
                Cue::Cancelled,
                Cue::Error,
            ] {
                cue_control.set_length(cue, Duration::ZERO);
            }
            Ok(Loaded {
                recognizer,
                wake,
                cues,
                recorder: Recorder::disabled(),
                http: reqwest::Client::new(),
                chat: None,
                local: None,
            })
        }

        fn input(&self, gate: InputGate, _: Option<String>, _: Metrics) -> SwitchMic {
            let (entered, release) = if self.loads.get() == 2 {
                self.open_gate
                    .borrow_mut()
                    .take()
                    .map_or((None, None), |(e, r)| (Some(e), Some(r)))
            } else {
                (None, None)
            };
            SwitchMic {
                gate,
                opened: false,
                held: None,
                entered,
                release,
                replacing: (self.loads.get() == 2)
                    .then(|| self.replace_gate.borrow_mut().take())
                    .flatten(),
            }
        }
    }

    async fn wait_status(
        status: &mut watch::Receiver<Status>,
        label: &str,
        mut matches: impl FnMut(&Status) -> bool,
    ) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while !matches(&status.borrow_and_update()) {
                status.changed().await.unwrap();
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{label}: last status {:?}", *status.borrow()));
    }

    #[tokio::test(start_paused = true)]
    async fn switching_the_live_recognizer_shows_loading_until_a_hold_reaches_it() {
        use std::collections::VecDeque;
        use thalvi_desktop::recognizer::FakeRecognizer;

        let on_device = DesktopConfig::from_json_str(
            r#"{"stt":{"entries":[{"kind":"on_device","id":"dev","name":"On this computer","active":true,"model":"nemotron_160ms"}]}}"#,
        )
        .unwrap();
        let streaming = DesktopConfig::from_json_str(
            r#"{"stt":{"entries":[{"kind":"realtime","id":"rig","name":"Rig","active":true,"address":"ws://127.0.0.1:1","model":"test"},{"kind":"on_device","id":"dev","name":"On this computer","active":false,"model":"nemotron_160ms"}]}}"#,
        )
        .unwrap();
        assert!(needs_rebuild(&on_device, &streaming));

        for press_during_loading in [false, true] {
            LocalSet::new()
                .run_until(async {
                    let (first_rec, _first_ctl) = FakeRecognizer::new();
                    let (second_rec, mut second_ctl) = FakeRecognizer::new();
                    second_ctl.fail("Could not reach the speech server.");

                    let (load_entered_tx, load_entered) = oneshot::channel();
                    let (load_release, load_release_rx) = oneshot::channel();
                    let (open_entered_tx, open_entered) = oneshot::channel();
                    let (open_release, open_release_rx) = oneshot::channel();
                    let lab = SwitchLab {
                        recognizers: RefCell::new(VecDeque::from([first_rec, second_rec])),
                        load_gate: RefCell::new(Some((load_entered_tx, load_release_rx))),
                        open_gate: RefCell::new(Some((open_entered_tx, open_release_rx))),
                        replace_gate: RefCell::new(None),
                        loads: Cell::new(0),
                    };
                    let (link, ends, _) = EngineLink::wire(&on_device, false);
                    let mut status = link.status_updates();
                    let running = tokio::task::spawn_local(ends.run(
                        on_device.clone(),
                        false,
                        lab,
                        Arc::new(Delivery::new(TestHost::default())),
                        Arc::new(History::at("unused-switch-history")),
                        Arc::new(Drafts::default()),
                    ));

                    wait_status(&mut status, "initial recognizer ready", |s| {
                        *s == Status::Listening
                    })
                    .await;

                    link.begin_rebuild();
                    link.send(Control::Apply(Box::new(streaming.clone())));
                    assert!(matches!(link.status(), Status::Loading { .. }));

                    tokio::time::timeout(Duration::from_secs(5), load_entered)
                        .await
                        .unwrap()
                        .unwrap();
                    assert!(matches!(link.status(), Status::Loading { .. }));
                    if press_during_loading {
                        link.hold_input().set(true);
                        link.hold_input().set(false);
                    }

                    load_release.send(()).unwrap();
                    tokio::time::timeout(Duration::from_secs(5), open_entered)
                        .await
                        .unwrap()
                        .unwrap();
                    assert!(matches!(link.status(), Status::Loading { .. }));
                    open_release.send(()).unwrap();

                    if press_during_loading {
                        wait_status(&mut status, "press during Loading refused", |s| {
                            matches!(s, Status::Failed { headline, .. } if *headline == Refusal::MicrophoneClosed.headline())
                        })
                        .await;
                    } else {
                        wait_status(&mut status, "switched recognizer ready", |s| {
                            *s == Status::Listening
                        })
                        .await;
                    }

                    link.hold_input().set(true);
                    wait_status(&mut status, "hold reaches new recognizer", |s| {
                        matches!(s, Status::Failed { notice, headline, .. }
                            if notice.contains("Could not reach the speech server.")
                            && *headline != Refusal::MicrophoneClosed.headline())
                    })
                    .await;
                    link.hold_input().set(false);

                    link.send(Control::Quit);
                    running.await.unwrap();
                })
                .await;
        }
    }

    #[tokio::test]
    async fn quit_stops_during_a_blocked_engine_rebuild_without_waiting_for_load() {
        use std::collections::VecDeque;
        use thalvi_desktop::recognizer::FakeRecognizer;

        let initial =
            DesktopConfig::from_json_str(r#"{"wake":{"capture":{"model":"hey_thalvi"}}}"#).unwrap();
        let switched =
            DesktopConfig::from_json_str(r#"{"wake":{"capture":{"model":"hey_jarvis"}}}"#).unwrap();

        LocalSet::new()
            .run_until(async {
                let (first_rec, _first_ctl) = FakeRecognizer::new();
                let (second_rec, _second_ctl) = FakeRecognizer::new();
                let (load_entered_tx, load_entered) = oneshot::channel();
                // Kept alive and never signalled: Quit must drop the load future instead of waiting.
                let (_load_release, load_release_rx) = oneshot::channel();
                let lab = SwitchLab {
                    recognizers: RefCell::new(VecDeque::from([first_rec, second_rec])),
                    load_gate: RefCell::new(Some((load_entered_tx, load_release_rx))),
                    open_gate: RefCell::new(None),
                    replace_gate: RefCell::new(None),
                    loads: Cell::new(0),
                };
                let (link, ends, _) = EngineLink::wire(&initial, false);
                let mut status = link.status_updates();
                let running = tokio::task::spawn_local(ends.run(
                    initial.clone(),
                    false,
                    lab,
                    Arc::new(Delivery::new(TestHost::default())),
                    Arc::new(History::at("unused-quit-rebuild-history")),
                    Arc::new(Drafts::default()),
                ));

                wait_status(&mut status, "initial recognizer ready", |s| {
                    *s == Status::Listening
                })
                .await;

                link.begin_rebuild();
                link.send(Control::Apply(Box::new(switched)));
                tokio::time::timeout(Duration::from_secs(5), load_entered)
                    .await
                    .expect("rebuild entered load")
                    .expect("load_entered sender");

                link.stop();
                tokio::time::timeout(Duration::from_secs(2), running)
                    .await
                    .expect("quit stops without waiting for the blocked load")
                    .expect("runner exited cleanly");
            })
            .await;
    }
}
