//! Runs the capture engine on its own thread and follows the app's control messages.

use std::path::PathBuf;
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde::Serialize;
use thalvi_desktop::chosen::Unloaded;
use thalvi_desktop::config::DesktopConfig;
use thalvi_desktop::delivery::Delivery;
use thalvi_desktop::draft::Drafts;
use thalvi_desktop::engine::Screen;
use thalvi_desktop::feed::{Clip, Feed, FeedEnd};
use thalvi_desktop::history::Store as History;
use thalvi_desktop::hold::{HoldInput, KeyState, ListKey, Presses, Refusal};
use thalvi_desktop::host::{
    Desktop, HoldReport, HostError, KeyGrant, StatusAnnouncer, WindowApp, status_announcer,
};
use thalvi_desktop::learn::{FieldLimit, Learning};
use thalvi_desktop::metrics::Recorder;
use thalvi_desktop::models::ListedSpeech;
use thalvi_desktop::speech_device::SpeechDevices;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::LocalSet;

use crate::app::ActiveDownloads;
use crate::status::{Failure, STARTING_NOTICE, Status};
use crate::update::Stop;
pub(crate) use apply::needs_rebuild;
use publisher::Publisher;
use rig::{DesktopRig, Rig};
use run::{Runner, Shared};

mod apply;
mod command;
mod lock;
mod microphone;
mod pick;
mod publisher;
mod requests;
mod rig;
mod run;
mod settle;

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
    Command(Box<command::Command>),
    /// Off closes the microphone; on opens it again.
    SetListening(bool),
    /// Toggle the runner-owned listening intent, including while starting.
    ToggleListening,
    /// Cancels the capture in progress, and stops a file being fed.
    Cancel,
    /// A key of the open list of recent dictations; nothing without one.
    ListKey(ListKey),
    /// Plays a file's audio in place of the microphone's.
    Feed(Feed),
    /// Takes new settings in between captures.
    Apply(Box<DesktopConfig>),
    /// The desktop refused to report the hold key; the notice says so in plain words.
    HoldKeyFailed(String),
    /// The desktop can report the hold keys again.
    HoldKeyWorks,
    /// The desktop refused to report the Control key; the notice says so in plain words.
    CommandKeyFailed(String),
    /// The desktop can report the Control key again.
    CommandKeyWorks,
    /// The status overlay failed, or recovered (`None`). Shown while nothing else has failed.
    Overlay(Option<Failure>),
    /// Stops for an update, but only if nothing is going on.
    RestartIfIdle(Restart),
    /// A download of this catalog model finished; load it if the active entry uses it and it is not loaded.
    ReloadSpeechModel(ListedSpeech),
    /// Settings checks or downloads a model, which puts off freeing the memory of idle ones.
    ModelsUsed,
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
/// listening is paused, or answers why Thalvi cannot stop; it runs only once the engine has found
/// itself idle.
pub struct Restart {
    prepare: Box<dyn FnOnce(bool) -> Result<(), Stop> + Send>,
    reply: oneshot::Sender<Stop>,
}

impl Restart {
    pub fn new(
        prepare: impl FnOnce(bool) -> Result<(), Stop> + Send + 'static,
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
    pub(crate) command: command::Toggle,
    pub(crate) control: mpsc::UnboundedSender<Control>,
    /// Set on quit, so an engine build stops at once while other controls wait in order.
    quitting: watch::Sender<bool>,
    publisher: Arc<Publisher>,
    status: watch::Receiver<Status>,
    level: watch::Receiver<f32>,
    audio: watch::Receiver<AudioStatus>,
    feeding: watch::Receiver<bool>,
    stopped: Mutex<std_mpsc::Receiver<()>>,
    key: HoldInput,
    /// What a desktop that hands out keys itself has given; `None` where Thalvi binds them.
    pub(crate) key_grant: watch::Sender<Option<KeyGrant>>,
    screen: watch::Sender<Screen>,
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
                let http = match thalvi_desktop::secondary::provider_client() {
                    Ok(http) => http,
                    Err(error) => {
                        let _ = ready_tx.send(Err(format!("Thalvi could not start: {error}")));
                        return;
                    }
                };
                let _ = ready_tx.send(Ok(()));
                let rig = DesktopRig {
                    http,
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
        thalvi_desktop::host::follow_screen(link.screen_lock())
            .map_err(|error| format!("Thalvi could not start: {error}"))?;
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
        let (screen, screen_state) = watch::channel(Screen::default());
        let (stopped_tx, stopped) = std_mpsc::channel();
        let link = Self {
            command: command::Toggle::new(control.clone()),
            control,
            quitting,
            publisher: Arc::clone(&publisher),
            status,
            level,
            audio,
            feeding,
            stopped: Mutex::new(stopped),
            key,
            key_grant: watch::Sender::new(None),
            screen,
            last_writing_window: Arc::clone(&last_writing_window),
        };
        let ends = RunnerEnds {
            control: control_rx,
            publisher,
            level: Arc::new(level_tx),
            audio: audio_tx,
            feeding: Arc::new(feeding_tx),
            key: key_state,
            screen: screen_state,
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

    /// That the speech model was unloaded to free memory, until something loads it again.
    #[must_use]
    pub fn unloaded_updates(&self) -> watch::Receiver<Option<Unloaded>> {
        self.publisher.unloaded.subscribe()
    }

    /// Where the hold key's presses and releases come in.
    #[must_use]
    pub fn hold_input(&self) -> HoldInput {
        self.key.clone()
    }

    pub fn send(&self, control: Control) {
        match &control {
            Control::Cancel
            | Control::Quit
            | Control::SetListening(false)
            | Control::ToggleListening => {
                self.command.stop();
            }
            _ => {}
        }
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

    /// Tells the user about a Control key problem found after the key was set up.
    pub fn command_problems(&self) -> impl Fn(HoldReport) + Send + Sync + 'static {
        let control = self.control.clone();
        move |notice| {
            let _ = control.send(match notice {
                HoldReport::Problem(notice) => Control::CommandKeyFailed(notice),
                HoldReport::Working => Control::CommandKeyWorks,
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

    /// Stops the engine for an update unless it is in use or one of `downloads` runs, which could
    /// not resume. `save` keeps what the next start needs, given whether listening is paused.
    pub(crate) async fn stop_if_idle(
        &self,
        downloads: Arc<ActiveDownloads>,
        save: impl FnOnce(bool) -> Result<(), String> + Send + 'static,
    ) -> Stop {
        let (reply, answer) = oneshot::channel();
        self.send(Control::RestartIfIdle(Restart::new(
            move |paused| {
                // Read when the engine answers: a download can start while the request waits.
                if downloads.has_active() {
                    return Err(Stop::Busy);
                }
                save(paused).map_err(Stop::Refused)
            },
            reply,
        )));
        answer
            .await
            .unwrap_or_else(|_| Stop::Refused("Thalvi's engine is not running.".to_owned()))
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
    screen: watch::Receiver<Screen>,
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
                screen: self.screen,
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

fn report_refusal(recorder: &Recorder, refusal: Refusal, count: u64) {
    refusal.record(recorder, count, None);
    println!("{}", refusal.notice());
}

#[cfg(test)]
mod controls;

#[cfg(test)]
mod tests;
