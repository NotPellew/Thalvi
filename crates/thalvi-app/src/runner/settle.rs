//! What becomes of a finished capture: its delivery, its place in the history and the status it leaves.

use std::cell::{OnceCell, RefCell};
use std::future::Future;
use std::pin::pin;
use std::sync::{Arc, PoisonError};

use thalvi_desktop::capture::CaptureRoute;
use thalvi_desktop::config::DesktopConfig;
use thalvi_desktop::delivery::{AudioCopy, Bound, Delivery, Finished};
use thalvi_desktop::draft::{Draft, Drafts};
use thalvi_desktop::engine::{
    AudioClip, AudioHold, AudioHoldOutcome, CaptureError, CaptureOutcome, Captured, FrameSource,
    Screen,
};
use thalvi_desktop::entries::LiveKind;
use thalvi_desktop::history::{Capture, Store as History};
use thalvi_desktop::hold::{Presses, Refusal};
use thalvi_desktop::host::{AudioDelivery, Host};
use thalvi_desktop::learn::{FieldLimit, FieldProbe, Learning, watch};
use thalvi_desktop::metrics::{Dictation, Recorder};
use thalvi_desktop::recognizer::RecognizerError;
use tokio::sync::{oneshot, watch};

use super::lock::{Stopped, withheld};
use super::requests::{Requests, drive};
use super::rig::{Rig, Session};
use super::run::{Flow, Runner};
use super::{pressed, report_refusal, stop_watch};
use crate::status::{Failure, FailureKind, LighterModel, Mode};

impl<S: Rig> Runner<S> {
    /// Takes one capture from the wake word to its delivery.
    #[expect(
        clippy::too_many_lines,
        reason = "one capture's drive, settle and the notes it leaves are one sequence"
    )]
    pub(super) async fn capture(&mut self) -> Flow {
        stop_watch(&mut self.watch_cancel);
        let bound = {
            let Some(session) = self.session.as_ref() else {
                return Flow::Continue;
            };
            let bound = self.delivery.bind(session.engine.recorder()).await;
            bound.until_locked(&self.screen)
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
        let mut requests;
        let mut silent = false;
        let (mut finished, route, ignored, note, undelivered, behind, length_stop) = {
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
                command_problem,
                unshown,
                learning,
                watch_enabled,
                watch_cancel,
                stopped_by_lock,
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
            requests = Requests::carrying(hold_problem, command_problem, unshown);
            let finishing = OnceCell::new();
            let settled = Box::pin(drive(
                async {
                    let step = match engine.capture(frames, window).await {
                        Captured::Settled(settled) => return settled,
                        Captured::Finishing(step) => step,
                    };
                    finishing.get_or_init(|| step.canceller());
                    let locked = async {
                        frames.locked().await;
                        // Cuts the capture's cue, as a cancel does.
                        handle.cancel();
                    };
                    step.finish(locked, || engine.end_capture()).await
                },
                control,
                || {
                    handle.cancel();
                    if let Some(cancel) = finishing.get() {
                        cancel.cancel();
                    }
                    feeder.cancel();
                },
                &mut requests,
            ))
            .await;
            let mut ignored = engine.take_ignored();
            let (outcome, cleanup) = settled
                .map(|settled| (settled.outcome, settled.cleanup))
                .unzip();
            let cleanup = cleanup.unwrap_or_default();
            let note = [cleanup.note, engine.take_release_note()]
                .into_iter()
                .flatten()
                .reduce(|said, next| format!("{said} {next}"));
            match outcome {
                None => {
                    // The wake word closed the gate and only a capture opens it again.
                    // The control that ended it never reached the cancel callback.
                    gate.set_enabled(true);
                    feeder.cancel();
                    (
                        None,
                        None,
                        ignored,
                        None,
                        FailureKind::Delivery,
                        false,
                        false,
                    )
                }
                Some(outcome) => {
                    let locked = !requests.ended && frames.stopped();
                    let outcome = if locked { withheld(outcome) } else { outcome };
                    if locked {
                        *stopped_by_lock = Stopped::of(&outcome);
                    }
                    silent = matches!(
                        &outcome,
                        CaptureOutcome::Failed {
                            error: CaptureError::MicStopped,
                            ..
                        }
                    );
                    let route = match &outcome {
                        CaptureOutcome::Accepted(request) => Some(request.route),
                        _ => None,
                    };
                    if let (false, Some(route)) = (requests.ended, route) {
                        publisher.mode(Mode::Delivering(route));
                    }
                    let refused = RefCell::new(Vec::new());
                    let dictation = engine.take_dictation();
                    let length_stop = engine.take_length_stop();
                    let finished = Settling {
                        delivery,
                        history,
                        drafts,
                        config,
                        recorder: engine.recorder(),
                        dictation,
                        length_stop,
                        learning,
                        watch_enabled,
                        watch_cancel,
                    }
                    .settle(
                        &outcome,
                        cleanup.record.as_ref(),
                        requests.ended || locked,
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
                        length_stop,
                    )
                }
            }
        };
        if length_stop && let Some(finished) = finished.as_mut() {
            cut_short_notice(&mut finished.notice);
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
        if silent {
            self.microphone_silent();
        }
        self.after_capture(requests, mode, offer)
    }

    pub(super) async fn audio_hold(&mut self, hold: AudioHold) -> Flow {
        stop_watch(&mut self.watch_cancel);
        let Some(Session {
            engine,
            handle,
            frames: Some(frames),
            feeder,
            ..
        }) = &mut self.session
        else {
            return Flow::Continue;
        };
        self.publisher.woke(None, true);
        self.publisher.mode(Mode::Idle);
        let mut requests = Requests::carrying(
            &mut self.hold_problem,
            &mut self.command_problem,
            &mut self.unshown,
        );
        let audio = self.config.audio.clone();
        let metrics = engine.recorder().metrics();
        let preview = self.config.overlay.show && self.config.overlay.draft;
        let mut target = None;
        let outcome = drive(
            async {
                let mut recording = pin!(engine.record_audio(frames, hold, preview));
                // Never wait for a focus probe on release or let a late result trigger paste.
                tokio::select! {
                    biased;
                    result = &mut recording => result,
                    bound = self.delivery.audio_target(metrics, &audio), if audio.paste() => {
                        if bound.is_some() {
                            self.publisher.woke(None, false);
                            target = bound;
                        }
                        recording.await
                    }
                }
            },
            &mut self.control,
            || {
                handle.cancel();
                feeder.cancel();
            },
            &mut requests,
        )
        .await;
        let (clip, stopped) = match outcome {
            Some(AudioHoldOutcome::Released(clip)) => (Some(clip), None),
            Some(AudioHoldOutcome::Stopped { clip, error }) => (clip, Some(error)),
            Some(AudioHoldOutcome::Cancelled) | None => (None, None),
        };
        if !requests.ended && frames.stopped() {
            self.stopped_by_lock =
                Some(clip.map_or(Stopped::Words { kept: false }, Stopped::Recording));
            return self.after_capture(requests, Mode::Idle, None);
        }
        let silent = matches!(stopped, Some(CaptureError::MicStopped));
        let mode = match (clip, stopped) {
            (Some(clip), stopped) if !requests.ended => {
                match copy_recording(
                    &self.delivery,
                    engine.recorder(),
                    &mut self.audio_copies,
                    &self.screen,
                    clip,
                    target.filter(|_| stopped.is_none()),
                    stopped,
                )
                .await
                {
                    Ok(mode) => mode,
                    Err(clip) => {
                        self.stopped_by_lock = Some(Stopped::Recording(clip));
                        Mode::Idle
                    }
                }
            }
            (None, Some(error)) => Mode::Failed(Failure {
                kind: FailureKind::Delivery,
                ..Failure::of(&error)
            }),
            _ => {
                feeder.cancel();
                Mode::Idle
            }
        };
        if silent {
            self.microphone_silent();
        }
        self.after_capture(requests, mode, None)
    }

    pub(super) fn after_capture(
        &mut self,
        mut requests: Requests,
        mode: Mode,
        offer: Option<LighterModel>,
    ) -> Flow {
        if let Some(config) = requests.pending.take() {
            self.pending = Some(config);
        }
        self.hold_problem = requests.hold_problem;
        self.command_problem = requests.command_problem;
        self.unshown = requests.unshown;
        if requests.quit {
            return Flow::Quit;
        }
        if let Some(model) = requests.reload {
            self.reload_speech_model(model);
        }
        self.show_result(told(mode, requests.refused.as_slice()), offer);
        if requests.listening_off {
            self.pause();
        }
        Flow::Continue
    }
}

/// What becomes of a finished capture: its delivery, unless a control ended the capture first,
/// and its place in the history and as the last draft either way.
pub(super) struct Settling<'a, H: Host + 'static> {
    pub(super) delivery: &'a Delivery<H>,
    pub(super) history: &'a Arc<History>,
    pub(super) drafts: &'a Arc<Drafts>,
    pub(super) config: &'a DesktopConfig,
    pub(super) recorder: &'a Recorder,
    /// The capture's name, which ties its history entry, draft and recordings together.
    pub(super) dictation: Option<Dictation>,
    pub(super) length_stop: bool,
    pub(super) learning: &'a Arc<Learning>,
    pub(super) watch_enabled: &'a watch::Sender<bool>,
    pub(super) watch_cancel: &'a mut Option<oneshot::Sender<()>>,
}

impl<H: Host + 'static> Settling<'_, H> {
    /// Delivers `outcome` unless `ended`, calling `refuse` for each press of the hold key
    /// meanwhile, and keeps what was dictated once. An ended capture reaches no host and is kept
    /// as cancelled.
    pub(super) async fn settle(
        &mut self,
        outcome: &CaptureOutcome,
        cleanup: Option<&(String, Option<String>)>,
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
            let delivery = self
                .delivery
                .finish(outcome, bound, self.config, self.recorder);
            if outcome.heard_nothing() {
                // Nothing is delivered: a press meanwhile starts the engine's next capture.
                let finished = delivery.await;
                key.skip();
                finished
            } else {
                while_delivering(delivery, key, refuse).await
            }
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
        cleanup: Option<&(String, Option<String>)>,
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
            CaptureOutcome::Accepted(request) if matches!(request.route, CaptureRoute::Task | CaptureRoute::Control)
        );
        let window = (!task).then(|| bound.window()).flatten();
        let draft = if !task
            && let Some(draft) = Draft::with_raw(
                kept,
                finished,
                bound,
                cleanup.and_then(|(_, raw)| raw.clone()),
                self.dictation.clone(),
            ) {
            Some(self.drafts.offer(draft))
        } else {
            None
        };
        let entry = Capture::of(kept, finished, window).map(|mut capture| {
            if let Some((how, _)) = cleanup {
                capture.cleanup = Some(how.clone());
            }
            capture.dictation.clone_from(&self.dictation);
            capture.length_stop = self.length_stop;
            self.history
                .record_in_background(self.config.history, capture)
        });
        (entry, draft)
    }
}

/// Adds what the hold key's ignored presses came to to the capture's final `mode`: a result stays
/// as it is, and the user is told besides.
pub(super) fn told(mode: Mode, ignored: &[Refusal]) -> Mode {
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
        Mode::Done {
            route,
            notice,
            in_window,
        } => Mode::Done {
            route,
            notice: format!("{notice} {extra}"),
            in_window,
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
pub(super) fn noted(mode: Mode, note: Option<String>) -> Mode {
    match (mode, note) {
        (
            Mode::Done {
                route,
                notice,
                in_window,
            },
            Some(note),
        ) => Mode::Done {
            route,
            notice: format!("{note} {notice}"),
            in_window,
        },
        (Mode::Failed(failure), Some(note)) => Mode::Failed(Failure {
            notice: format!("{note} {}", failure.notice),
            ..failure
        }),
        (mode, _) => mode,
    }
}

/// What the notice says when the model in use cannot keep up and no lighter one is offered.
const SERVER_RECOGNIZER_HINT: &str = "Pick a server recognizer in Settings → Speech & spelling.";

const CUT_SHORT_NOTE: &str = "Cut short: the recognizer repeated itself.";

/// Adds the cut-short note to a delivery notice, ending its own sentence first if it has none.
fn cut_short_notice(notice: &mut String) {
    if notice
        .chars()
        .last()
        .is_none_or(|last| !matches!(last, '.' | '!' | '?'))
    {
        notice.push('.');
    }
    notice.push(' ');
    notice.push_str(CUT_SHORT_NOTE);
}

/// Copies the recording `clip`, pastes it into `target` if there is one, and says how that went.
pub(super) async fn copy_recording<H: Host + 'static>(
    delivery: &Delivery<H>,
    recorder: &Recorder,
    copies: &mut tokio::task::JoinSet<()>,
    screen: &watch::Receiver<Screen>,
    clip: AudioClip,
    target: Option<H::Target>,
    stopped: Option<CaptureError>,
) -> Result<Mode, AudioClip> {
    let pasting = target.is_some();
    Ok(
        match delivery.copy_audio(recorder, clip, target, screen).await {
            Ok(AudioCopy::Deferred(clip)) => return Err(clip),
            Ok(AudioCopy::Published(file, delivery)) => {
                while copies.try_join_next().is_some() {}
                copies.spawn(file.expire());
                copied_recording(delivery, pasting, stopped)
            }
            Err(error) => Mode::Failed(Failure {
                headline: "Could not copy audio".to_owned(),
                ..Failure::of(&error)
            }),
        },
    )
}

/// What the overlay says once a recording is on the clipboard; `stopped` is why it ended early.
fn copied_recording(delivery: AudioDelivery, pasting: bool, stopped: Option<CaptureError>) -> Mode {
    if let Some(error) = stopped {
        return Mode::Failed(Failure {
            notice: format!("{error} The recording is on the clipboard."),
            kind: FailureKind::Delivery,
            ..Failure::of(&error)
        });
    }
    Mode::Done {
        route: CaptureRoute::Paste,
        notice: match delivery {
            AudioDelivery::Copied if pasting => "Not pasted · Ctrl+V to attach within 5 min",
            AudioDelivery::Copied => "Audio copied · Ctrl+V to attach within 5 min",
            AudioDelivery::PasteRequested => "Paste requested · Check the app",
            AudioDelivery::CheckDraft => "Check the app before pasting again",
        }
        .to_owned(),
        in_window: false,
    }
}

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
pub(super) fn undelivered(outcome: &CaptureOutcome) -> FailureKind {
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
pub(super) fn delivered(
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
                in_window: finished.in_window,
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

/// Runs `delivery`, calling `refuse` for each press of the hold key meanwhile.
pub(super) async fn while_delivering<T>(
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
