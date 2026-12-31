//! The status the app shows: derived from the view and published when it changes.

use std::sync::{Arc, Mutex, PoisonError};

use thalvi_desktop::capture::EndingPauses;
use thalvi_desktop::chosen::{Preload, Unloaded};
use thalvi_desktop::device::Step;
use thalvi_desktop::engine::{EngineState, Feedback};
use thalvi_desktop::hold::Refusal;
use thalvi_desktop::host::StatusAnnouncer;
use thalvi_desktop::report::{UserError, causes};
use tokio::sync::watch;

use crate::announcement::Announcements;
use crate::status::{Failure, FailureKind, LighterModel, Mode, Status, View, load_notice};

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
    pub(super) rebuilding: watch::Sender<bool>,
    /// That the speech model was unloaded to free memory, until something loads it again.
    pub(super) unloaded: watch::Sender<Option<Unloaded>>,
    /// The failure the last speech model load showed, so a reload clears that and no other.
    load_failure: Mutex<Option<Failure>>,
    /// What each published status change says to a screen reader.
    announcements: Announcements,
}

impl Publisher {
    #[cfg(test)]
    pub(super) fn new(out: watch::Sender<Status>, pauses: EndingPauses) -> Arc<Self> {
        Self::announcing(out, pauses, None)
    }

    pub(super) fn announcing(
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
            unloaded: watch::channel(None).0,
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

    pub(super) fn update(&self, change: impl FnOnce(&mut View)) {
        self.mutate(|state| change(&mut state.view));
    }

    pub(super) fn queue_rebuild(&self) {
        self.mutate(|state| {
            state.requested_apply += 1;
        });
    }

    pub(super) fn start_apply(&self) -> u64 {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.requested_apply
    }

    pub(super) fn set_applying(&self, applying: bool) {
        self.mutate(|state| {
            state.applying = applying;
        });
    }

    pub(super) fn finish_apply(&self, seq: u64) {
        self.mutate(|state| {
            state.completed_apply = state.completed_apply.max(seq);
            state.applying = false;
        });
    }

    /// The failure the status shows, if any.
    pub(super) fn failure(&self) -> Option<Failure> {
        match &self
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .view
            .mode
        {
            Mode::Failed(failure) => Some(failure.clone()),
            _ => None,
        }
    }

    pub(super) fn failed(&self) -> bool {
        matches!(
            self.state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .view
                .mode,
            Mode::Failed(_)
        )
    }

    /// Whether the engine is downloading its speech model now.
    pub(super) fn downloading(&self) -> bool {
        matches!(
            self.state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .view
                .loading,
            Some(Step::Fetching(_) | Step::Downloading(..))
        )
    }

    /// Whether the status shows the failure with this `headline`, which recovery may clear.
    pub(super) fn failed_with(&self, headline: &str) -> bool {
        matches!(
            &self
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .view
                .mode,
            Mode::Failed(failure) if failure.headline == headline
        )
    }

    pub(super) fn mode(&self, mode: Mode) {
        self.update(|view| {
            view.mode = mode;
            view.offer = None;
        });
    }

    /// Shows `mode`, offering `lighter` while it is the failure that suggests another model.
    pub(super) fn mode_with(&self, mode: Mode, lighter: Option<LighterModel>) {
        self.update(|view| {
            view.mode = mode;
            view.offer = lighter;
        });
    }

    /// Takes the offer off the failure, which stays until the next capture starts.
    pub(super) fn dismiss_offer(&self) {
        self.update(|view| view.offer = None);
    }

    /// The lighter model a failure currently offers.
    pub(super) fn offer(&self) -> Option<LighterModel> {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .view
            .offer
    }

    /// Shows the opened microphone listening, or the speech model load failure while the model is still missing.
    pub(super) fn microphone_opened(&self, model_missing: bool) {
        let load_failure = model_missing
            .then(|| {
                self.load_failure
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone()
            })
            .flatten();
        self.mode(load_failure.map_or(Mode::Idle, Mode::Failed));
    }

    /// Takes the speech model load failure off the status, if it still shows it, so the next load
    /// shows its progress or stays paused.
    pub(super) fn load_started(&self, resting: Mode) {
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
                view.mode = resting;
            }
        });
    }

    /// A capture started at the wake: in `window` when one was bound, on a desktop that `copies`
    /// the text to the clipboard or pastes it.
    pub(super) fn woke(&self, window: Option<String>, copies: bool) {
        self.update(|view| {
            view.copies = copies;
            // The clipboard is no window to name; the label and the notice say what happens.
            view.target = window.filter(|_| !copies);
            // Kept, the last capture's result would be announced again under the new window's name.
            if matches!(view.mode, Mode::Done { .. }) {
                view.mode = Mode::Idle;
            }
        });
    }

    pub(super) fn unloaded(&self, unloaded: Option<Unloaded>) {
        self.unloaded
            .send_if_modified(|current| std::mem::replace(current, unloaded) != unloaded);
    }

    pub(super) fn loading(&self, load: Option<Step>) {
        self.update(|view| view.loading = load);
    }

    /// Says why a press of the hold key started nothing. A refusal that only repeats an earlier
    /// failure does not hide it, and followers hear of it even when the status is unchanged, so
    /// an overlay that has hidden the failure shows it again.
    pub(super) fn refused(&self, refusal: Refusal) {
        // Paused and an empty paste-last answer the press itself, so they replace an older failure.
        if matches!(refusal, Refusal::Paused | Refusal::NothingToPaste) || !self.failed() {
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
    pub(super) fn view(&self) -> View {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .view
            .clone()
    }

    pub(super) fn notice_sink(self: &Arc<Self>) -> Box<dyn Fn(&str)> {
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
    pub(super) fn status_sink(self: &Arc<Self>) -> Box<dyn Fn(Feedback<'_>)> {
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
pub(super) async fn load_showing(local: &(impl Preload + ?Sized), publisher: &Publisher) {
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
            && !matches!(
                view.mode,
                Mode::Paused | Mode::Picking { .. } | Mode::Delivering(_)
            )
        {
            view.mode = Mode::Failed(failure);
            view.offer = None;
        }
    });
}
