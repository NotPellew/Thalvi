//! The runner: its loop, each step of it and the controls it acts on between captures.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use thalvi_desktop::audio::AudioError;
use thalvi_desktop::chosen::Preload;
use thalvi_desktop::config::DesktopConfig;
use thalvi_desktop::delivery::Delivery;
use thalvi_desktop::draft::Drafts;
use thalvi_desktop::engine::{ListenError, Screen, UntilLocked, WakeTrigger};
use thalvi_desktop::entries::LiveKind;
use thalvi_desktop::history::Store as History;
use thalvi_desktop::hold::{KeyState, Presses, Refusal};
use thalvi_desktop::host::{HostError, WindowApp};
use thalvi_desktop::learn::Learning;
use thalvi_desktop::models::{ListedSpeech, ModelStore};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::lock::Stopped;
use super::publisher::{Publisher, load_showing};
use super::rig::{Rig, Session, build_session};
use super::{
    AudioStatus, Control, LearnFields, Restart, SetPasteKeys, pressed, report_refusal, stop_watch,
};
use crate::status::{Failure, FailureKind, Mode, load_notice};
use crate::update::Stop;

/// Whether a finished download calls for loading the model again: it is the one in use and should be loaded.
pub(super) fn reload_wanted<P: Preload + ?Sized>(uses_downloaded: bool, local: Option<&P>) -> bool {
    uses_downloaded && local.is_some_and(Preload::missing)
}

pub(super) enum Flow {
    Continue,
    Quit,
}

enum Woke {
    Trigger(Result<WakeTrigger, thalvi_desktop::engine::ListenError>),
    Control(Option<Control>),
    /// The models were not used for as long as the user keeps idle ones.
    Idle,
    /// A file playing with no microphone has ended, before it woke a capture.
    FileEnded,
}

/// What the app shares with the runner besides its controls.
pub(super) struct Shared<S: Rig> {
    pub(super) rig: S,
    pub(super) last_writing_window: Arc<Mutex<Option<WindowApp>>>,
    /// Whether the hold key is down.
    pub(super) key: watch::Receiver<KeyState>,
    pub(super) screen: watch::Receiver<Screen>,
    pub(super) quitting: watch::Receiver<bool>,
    pub(super) history: Arc<History>,
    pub(super) drafts: Arc<Drafts>,
    /// Whether a file's audio is being fed in place of the microphone's.
    pub(super) feeding: Arc<watch::Sender<bool>>,
    /// Whether listening starts paused.
    pub(super) paused: bool,
    pub(super) learning: Arc<Learning>,
    pub(super) watch_enabled: watch::Sender<bool>,
    pub(super) learn_fields: LearnFields,
    pub(super) paste_keys: SetPasteKeys,
}

pub(super) struct Runner<S: Rig> {
    pub(super) config: DesktopConfig,
    pub(super) session: Option<Session<S>>,
    pub(super) paused: bool,
    pub(super) stopping: bool,
    /// Set while listening wants a microphone it does not have.
    pub(super) reopen: Option<Reopen>,
    /// Why the microphone could not be opened. Kept so a file played instead does not clear it.
    pub(super) open_failure: Option<Failure>,
    /// Why the selected microphone could not be opened while another stays open.
    pub(super) microphone_problem: Option<String>,
    /// Settings that arrived during a capture.
    pub(super) pending: Option<DesktopConfig>,
    /// A refused hold key not yet shown.
    pub(super) hold_problem: Option<String>,
    /// A refused Control key not yet shown.
    pub(super) command_problem: Option<String>,
    /// The latest overlay or lighter-model failure not yet shown.
    pub(super) unshown: Option<Failure>,
    /// The Control key was pressed before the microphone opened and is not yet refused.
    pub(super) missed_command: bool,
    /// The app and title of the last window a capture was bound to. Settings offers it when it
    /// cannot read the window that was focused before it opened. The title never leaves this.
    pub(super) last_writing_window: Arc<Mutex<Option<WindowApp>>>,
    pub(super) control: mpsc::UnboundedReceiver<Control>,
    pub(super) publisher: Arc<Publisher>,
    pub(super) level: Arc<watch::Sender<f32>>,
    pub(super) audio: watch::Sender<AudioStatus>,
    pub(super) delivery: Arc<Delivery<S::Host>>,
    pub(super) history: Arc<History>,
    pub(super) drafts: Arc<Drafts>,
    feeding: Arc<watch::Sender<bool>>,
    pub(super) rig: S,
    /// Each clipboard WAV expires independently, including while a later capture runs.
    pub(super) audio_copies: tokio::task::JoinSet<()>,
    /// Loads the current engine's speech model.
    loading: Option<JoinHandle<()>>,
    /// When the models were last used, or last looked at to free their memory.
    idle_since: Instant,
    /// The hold key, for presses the engine is not listening for.
    pub(super) key: Presses,
    pub(super) key_state: watch::Receiver<KeyState>,
    pub(super) screen: watch::Receiver<Screen>,
    /// What the screen lock stopped and the user has not been told.
    pub(super) stopped_by_lock: Option<Stopped>,
    quitting: watch::Receiver<bool>,
    pub(super) learning: Arc<Learning>,
    pub(super) watch_enabled: watch::Sender<bool>,
    /// Starts and stops the field listener as the switch changes.
    learn_fields: LearnFields,
    /// Sets the host's paste-keys switch as it changes.
    paste_keys: SetPasteKeys,
    /// The listener's last requested state, so an unchanged setting does not restart it.
    field_listening: Option<bool>,
    /// The paste-keys switch's last requested state, so an unchanged setting does not re-set it.
    paste_keys_set: Option<bool>,
    /// Stops the field watch of the previous delivery when a newer one arrives.
    pub(super) watch_cancel: Option<oneshot::Sender<()>>,
}

impl<S: Rig> Runner<S> {
    pub(super) fn new(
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
            reopen: None,
            open_failure: None,
            microphone_problem: None,
            pending: None,
            hold_problem: None,
            command_problem: None,
            unshown: None,
            missed_command: false,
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
            audio_copies: tokio::task::JoinSet::new(),
            loading: None,
            idle_since: Instant::now(),
            key: Presses::new(shared.key.clone()),
            key_state: shared.key,
            screen: shared.screen,
            stopped_by_lock: None,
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

    pub(super) async fn run(mut self) {
        let config = self.config.clone();
        self.set_learning(config.stt.learn_from_corrections);
        self.set_paste_keys(config.gnome_paste);
        self.start(config).await;
        while let Flow::Continue = Box::pin(self.step()).await {}
        self.audio_copies.shutdown().await;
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
    pub(super) async fn build_interruptible(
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
    pub(super) fn load_speech_model(&mut self) {
        if let Some(loading) = self.loading.take() {
            loading.abort();
        }
        self.idle_since = Instant::now();
        self.publisher.load_started(self.resting_mode());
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
    pub(super) fn reload_speech_model(&mut self, downloaded: ListedSpeech) {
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

    /// When models that stay unused give their memory back; `None` when they keep it.
    pub(super) fn idle_at(&self) -> Option<Instant> {
        let after = self.config.stt.unload_after?;
        Some(self.idle_since + after.duration())
    }

    /// Frees the memory of idle models. A model that is still loading is looked at after another idle time.
    pub(super) fn free_memory(&mut self) {
        self.idle_since = Instant::now();
        if let Some(session) = self.session.as_mut()
            && session.engine.free_memory()
        {
            println!("Unloaded the idle models to free memory.");
        }
    }

    pub(super) fn fail(&mut self, failure: Failure) {
        println!("{}", failure.notice);
        self.publisher.mode(Mode::Failed(failure));
    }
}

impl<S: Rig> Runner<S> {
    async fn step(&mut self) -> Flow {
        if self.stopping {
            return Flow::Quit;
        }
        let local = self
            .session
            .as_ref()
            .and_then(|session| session.local.as_ref());
        self.publisher.unloaded(local.and_then(Preload::unloaded));
        if self.screen.borrow().is_locked() {
            return self.while_locked().await;
        }
        // Applying settings opens the microphone again, which would clear what is shown before it.
        if let Some(config) = self.pending.take() {
            self.apply(config).await;
            return Flow::Continue;
        }
        self.tell_stopped().await;
        if std::mem::take(&mut self.missed_command) {
            self.refuse_unheard(1);
        }
        self.show_hold_problem();
        self.show_unshown();
        if self.feed_only() && !*self.feeding.borrow() {
            self.end_unopened_feed();
        }
        let feed_only = self.feed_only();
        let idle_at = self.idle_at();
        let (
            false,
            Some(Session {
                engine,
                frames: Some(frames),
                ..
            }),
        ) = (self.paused, self.session.as_mut())
        else {
            return self.while_not_listening(idle_at).await;
        };
        frames.resume();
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
                    () = until(idle_at) => Woke::Idle,
                }
            }
        };
        match woke {
            Woke::Control(Some(control)) => self.handle(control).await,
            Woke::Control(None) => Flow::Quit,
            Woke::Idle => {
                self.free_memory();
                Flow::Continue
            }
            Woke::FileEnded => {
                self.end_unopened_feed();
                Flow::Continue
            }
            Woke::Trigger(Ok(WakeTrigger::Audio(hold))) => {
                self.publisher.unloaded(None);
                let flow = Box::pin(self.audio_hold(hold)).await;
                self.idle_since = Instant::now();
                flow
            }
            Woke::Trigger(Ok(WakeTrigger::PasteLast(release))) => {
                Box::pin(self.paste_last(release)).await
            }
            Woke::Trigger(Ok(WakeTrigger::Capture | WakeTrigger::Key)) => {
                self.publisher.unloaded(None);
                let flow = Box::pin(self.capture()).await;
                self.idle_since = Instant::now();
                flow
            }
            Woke::Trigger(Err(ListenError::Audio(AudioError::ScreenLocked))) => Flow::Continue,
            Woke::Trigger(Err(error)) => self.stopped_listening(error, true).await,
        }
    }

    /// Waits while paused or without a microphone.
    async fn while_not_listening(&mut self, idle_at: Option<Instant>) -> Flow {
        let retry = (!self.paused && self.session.is_some())
            .then_some(self.reopen.as_ref())
            .flatten()
            .map(|reopen| reopen.at);
        self.key.skip();
        let next = tokio::select! {
            next = next(&mut self.control, &mut self.key, retry) => next,
            () = until(idle_at) => {
                self.free_memory();
                return Flow::Continue;
            }
        };
        match next {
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
        }
    }

    /// Replaces a microphone that failed while nothing was being captured, or says why it is gone.
    /// Counts the engine's unhandled presses unless `count_presses` is false, as behind a screen
    /// lock where keys are blocked and earlier presses were already refused.
    pub(super) async fn stopped_listening(
        &mut self,
        error: ListenError,
        count_presses: bool,
    ) -> Flow {
        if self.feed_only() {
            self.end_unopened_feed();
            return Flow::Continue;
        }
        tracing::warn!(?error, "listening stopped");
        let failure = if matches!(error, ListenError::Audio(AudioError::Stalled)) {
            match self.microphone_stalled().await {
                Ok(()) => return Flow::Continue,
                Err(failure) => failure,
            }
        } else {
            Failure::of(&error)
        };
        let missed = if count_presses {
            self.session.as_mut().map_or(0, |session| {
                let mut presses = session.engine.unhandled_presses();
                pressed(&mut presses)
            })
        } else {
            0
        };
        self.close_microphone();
        // A capture that failed with the microphone has said where its text went.
        if !self.publisher.failed() {
            self.fail(failure);
        }
        self.refuse_unheard(missed);
        self.reopen = Some(Reopen::after(0));
        Flow::Continue
    }

    /// Refuses `count` presses of the hold key that came while no engine was listening.
    pub(super) fn refuse_unheard(&self, count: u64) {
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
    pub(super) fn refuse_press(&self, refusal: Refusal, count: u64) {
        if let Some(session) = &self.session {
            report_refusal(session.engine.recorder(), refusal, count);
        } else {
            println!("{}", refusal.notice());
        }
        self.publisher.refused(refusal);
    }

    /// Acts on a control message while nothing is being captured.
    pub(super) async fn handle(&mut self, control: Control) -> Flow {
        match control {
            Control::Command(request) => {
                self.publisher.unloaded(None);
                let flow = Box::pin(self.command(*request)).await;
                self.idle_since = Instant::now();
                return flow;
            }
            Control::SetListening(on) => self.set_listening(on).await,
            Control::ToggleListening => self.set_listening(self.paused).await,
            Control::Cancel => {
                if let Some(session) = &self.session {
                    session.feeder.cancel();
                }
            }
            // The list closed before its key arrived.
            Control::ListKey(_) => {}
            Control::Feed(feed) => match self.session.as_mut() {
                // A missing microphone still takes the file. The device stays closed.
                Some(session) if !self.paused => {
                    if session.frames.is_none() {
                        let clip = session.feeder.without_microphone();
                        session.frames = Some(UntilLocked::new(clip, &self.screen));
                    }
                    session.feeder.start(feed);
                }
                _ => feed.refuse("Thalvi is not listening."),
            },
            Control::Apply(config) => self.apply(*config).await,
            Control::HoldKeyFailed(notice) => self.hold_problem = Some(notice),
            Control::HoldKeyWorks => {
                self.hold_problem = None;
                self.keys_recovered(true);
            }
            Control::CommandKeyFailed(notice) => self.command_problem = Some(notice),
            Control::CommandKeyWorks => {
                self.command_problem = None;
                self.keys_recovered(false);
            }
            Control::Overlay(failure) => self.overlay(failure),
            Control::ReloadSpeechModel(model) => self.reload_speech_model(model),
            Control::ModelsUsed => self.idle_since = Instant::now(),
            Control::DismissError => self.publisher.dismiss_offer(),
            Control::OfferFailed(notice) => {
                let offer = self.publisher.offer();
                self.publisher
                    .mode_with(Mode::Failed(switch_failure(notice)), offer);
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
                // A restart would lose what the screen lock stopped.
                if self.stopped_by_lock.is_some() {
                    let _ = restart.reply.send(Stop::Busy);
                    return Flow::Continue;
                }
                let busy = Busy {
                    held: self.key_state.borrow().is_down(),
                    feeding: *self.feeding.borrow(),
                    downloading: self.publisher.downloading(),
                };
                return answer_restart(restart, self.paused, busy);
            }
            Control::Quit => return Flow::Quit,
        }
        Flow::Continue
    }

    /// Keeps an overlay failure to show while the engine itself is fine, and clears it on recovery.
    fn overlay(&mut self, failure: Option<Failure>) {
        if failure.is_none() && self.publisher.failed_with("Status overlay unavailable") {
            self.publisher.mode(self.resting_mode());
        }
        note_overlay(&mut self.unshown, failure);
    }

    /// Between captures: paused while the microphone is closed, otherwise the engine's own state.
    fn resting_mode(&self) -> Mode {
        if self.paused {
            Mode::Paused
        } else {
            Mode::Idle
        }
    }

    /// Shows a refused hold key once nothing else is on the status: the failure stays until the
    /// next capture or resumed listening, like any other.
    pub(super) fn show_hold_problem(&mut self) {
        if self.paused {
            return;
        }
        let shown = self.publisher.failure();
        let (hold, command) = match &shown {
            Some(failure) => match key_problem_notices(failure) {
                Some(notices) => notices,
                None => return,
            },
            None => (None, None),
        };
        let hold = self.hold_problem.take().or(hold);
        let command = self.command_problem.take().or(command);
        let failure = match (hold, command) {
            (Some(hold), Some(command)) => keys_failure(hold, command),
            (Some(notice), None) => hold_failure(notice),
            (None, Some(notice)) => command_failure(notice),
            (None, None) => return,
        };
        if shown.as_ref() != Some(&failure) {
            self.fail(failure);
        }
    }

    /// Clears a key source's shown problem, keeping the other source's problem shown.
    fn keys_recovered(&mut self, hold: bool) {
        let Some(failure) = self.publisher.failure() else {
            return;
        };
        let applies = match failure.headline.as_str() {
            HOLD_UNAVAILABLE => hold,
            COMMAND_UNAVAILABLE => !hold,
            BOTH_UNAVAILABLE => {
                let [hold_notice, command_notice] = failure.causes.as_slice() else {
                    return;
                };
                if hold {
                    self.command_problem
                        .get_or_insert_with(|| command_notice.clone());
                } else {
                    self.hold_problem.get_or_insert_with(|| hold_notice.clone());
                }
                true
            }
            _ => false,
        };
        if !applies {
            return;
        }
        self.publisher.mode(self.resting_mode());
        self.show_hold_problem();
    }

    /// Shows the kept overlay or lighter-model failure once no other failure is on the status.
    fn show_unshown(&mut self) {
        if !self.publisher.failed()
            && let Some(failure) = self.unshown.take()
        {
            self.fail(failure);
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
            self.publisher.mode(self.resting_mode());
        } else if self.session.is_some() {
            self.open_microphone().await;
        } else {
            self.start(self.config.clone()).await;
        }
    }

    /// Tells the host the paste-keys switch changed, once at start and when an applied config
    /// changes it. A desktop that always pastes itself answers `Unsupported`, which is ignored.
    pub(super) fn set_paste_keys(&mut self, on: bool) {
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
    pub(super) fn set_learning(&mut self, on: bool) {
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

    pub(super) fn pause(&mut self) {
        self.paused = true;
        self.reopen = None;
        self.close_microphone();
        self.publisher.mode(Mode::Paused);
    }
}

const HOLD_UNAVAILABLE: &str = "Hold key unavailable";
const COMMAND_UNAVAILABLE: &str = "Control key unavailable";
const BOTH_UNAVAILABLE: &str = "Hold keys and Control key unavailable";

/// The failure that tells the user the hold key is not working.
pub(super) fn hold_failure(notice: String) -> Failure {
    Failure {
        kind: FailureKind::Other,
        causes: vec![notice.clone()],
        notice,
        headline: HOLD_UNAVAILABLE.to_owned(),
    }
}

/// The failure that tells the user the Control key is not working.
pub(super) fn command_failure(notice: String) -> Failure {
    Failure {
        kind: FailureKind::Other,
        causes: vec![notice.clone()],
        notice,
        headline: COMMAND_UNAVAILABLE.to_owned(),
    }
}

/// The failure that tells the user both the hold keys and the Control key are not working.
pub(super) fn keys_failure(hold: String, command: String) -> Failure {
    let notice = format!("{hold} {command}");
    Failure {
        kind: FailureKind::Other,
        causes: vec![hold, command],
        notice,
        headline: BOTH_UNAVAILABLE.to_owned(),
    }
}

/// The hold and Control notices a key failure shows.
fn key_problem_notices(failure: &Failure) -> Option<(Option<String>, Option<String>)> {
    match (failure.headline.as_str(), failure.causes.as_slice()) {
        (HOLD_UNAVAILABLE, [hold]) => Some((Some(hold.clone()), None)),
        (COMMAND_UNAVAILABLE, [command]) => Some((None, Some(command.clone()))),
        (BOTH_UNAVAILABLE, [hold, command]) => Some((Some(hold.clone()), Some(command.clone()))),
        _ => None,
    }
}

/// The failure that tells the user the lighter model could not be switched to.
pub(super) fn switch_failure(notice: String) -> Failure {
    Failure {
        kind: FailureKind::Other,
        notice,
        headline: "Could not switch model".to_owned(),
        causes: Vec::new(),
    }
}

/// Keeps the overlay's `failure` in `unshown`; its recovery (`None`) drops only an overlay failure.
pub(super) fn note_overlay(unshown: &mut Option<Failure>, failure: Option<Failure>) {
    if failure.is_some() || unshown.as_ref().is_some_and(Failure::is_overlay) {
        *unshown = failure;
    }
}

/// Answers a request to stop for an update. Only an idle engine agrees, and only after `prepare`
/// has saved what the next start needs; a refusal leaves the engine running.
pub(super) fn answer_restart(restart: Restart, paused: bool, busy: Busy) -> Flow {
    let Restart { prepare, reply } = restart;
    if busy.held || busy.feeding || busy.downloading {
        let _ = reply.send(Stop::Busy);
        return Flow::Continue;
    }
    match prepare(paused) {
        Ok(()) => {
            let _ = reply.send(Stop::Stopped);
            Flow::Quit
        }
        Err(stop) => {
            let _ = reply.send(stop);
            Flow::Continue
        }
    }
}

/// What keeps the engine from stopping for an update between captures.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Busy {
    /// A hold key is down.
    pub(super) held: bool,
    /// A clip is being fed.
    pub(super) feeding: bool,
    /// The engine is downloading its speech model.
    pub(super) downloading: bool,
}

/// How long to wait before reopening a microphone that `failures` attempts could not open.
pub(super) fn backoff(failures: u32) -> Duration {
    const STEPS: [u64; 3] = [1, 2, 5];
    Duration::from_secs(STEPS.get(failures as usize).copied().unwrap_or(5))
}

/// The next attempt to reopen the microphone; its time holds however often the runner wakes before it.
pub(super) struct Reopen {
    /// Reopen attempts that failed so far.
    pub(super) failures: u32,
    pub(super) at: Instant,
}

impl Reopen {
    /// The attempt that follows `failures` failed ones, after their [`backoff`].
    pub(super) fn after(failures: u32) -> Self {
        Self {
            failures,
            at: Instant::now() + backoff(failures),
        }
    }
}

pub(super) enum Next {
    Control(Option<Control>),
    Reopen,
    /// The hold key changed.
    Key,
}

/// Waits until `at`, or forever without one.
pub(super) async fn until(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// Waits for the next control or hold key change, or until `retry` comes.
pub(super) async fn next(
    control: &mut mpsc::UnboundedReceiver<Control>,
    key: &mut Presses,
    retry: Option<Instant>,
) -> Next {
    tokio::select! {
        received = control.recv() => Next::Control(received),
        () = until(retry) => Next::Reopen,
        // A key that cannot change any more is no reason to wake.
        Ok(()) = key.changed() => Next::Key,
    }
}
