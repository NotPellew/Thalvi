//! A capture's start: the wake cue and the recognizer becoming ready.

use std::collections::VecDeque;
use std::future::pending;
use std::pin::pin;
use std::rc::Rc;
use std::time::Duration;

use futures_util::future::{FutureExt, LocalBoxFuture};
use futures_util::stream::FuturesUnordered;
use serde_json::json;
use tokio::sync::watch;
use tokio::time::Instant;

use super::conclude::Concluded;
use super::interrupt::{interrupts_capture, take_interrupted_frames};
use super::live::{
    CueEnd, Done, Heard, Interruption, Live, Ready, Release, Started, Woke, cue_metric,
};
use super::release::take_queued_before;
use super::{
    CaptureError, CaptureOutcome, Captured, CuePlayer, Engine, EngineState, FinishCancel,
    Finishing, FrameSource, MIN_HOLD, READY_TIMEOUT, Settled, WakeDetector, until,
};
#[cfg(doc)]
use super::{EngineHandle, WakeTrigger};
use crate::capture::{CaptureRoute, CaptureSession};
use crate::cues::{Cue, Cues, Mic};
use crate::frame::Queued;
use crate::hold::Cutoff;
use crate::metrics::{Dictation, Event, Metrics};
use crate::recognizer::{Recognizer, RecognizerSession};
use crate::vad::VadDetector;

/// Whether any of the frames heard after the start cue holds speech.
fn speaks(frames: &[Queued]) -> bool {
    let mut vad = VadDetector::new();
    frames.iter().any(|queued| vad.speech(&queued.frame, false))
}

/// Why a hold ended before the recognizer could take any speech, and how the metrics name it.
fn released_early(pressed: Instant) -> (CaptureError, &'static str) {
    if pressed.elapsed() < MIN_HOLD {
        (CaptureError::HoldTooShort, "too_short")
    } else {
        (CaptureError::NothingHeard, "empty")
    }
}

/// Resolves with how far the download is once the model load downloads; never while it only reads
/// from disk, or when there is no load.
async fn download_started(load: &mut Option<watch::Receiver<crate::device::Step>>) -> u8 {
    if let Some(load) = load
        && let Ok(step) = load
            .wait_for(|step| step.download_percent().is_some())
            .await
        && let Some(percent) = step.download_percent()
    {
        return percent;
    }
    pending().await
}

/// What [`Engine::cue`] plays, for one without the engine.
pub(super) fn play_cue<C: CuePlayer + 'static>(
    player: &Rc<C>,
    cues_on: Cues,
    cue: Cue,
    mic: Mic,
    trigger: Instant,
) -> LocalBoxFuture<'static, CueEnd> {
    let player = Rc::clone(player);
    let on = cues_on.enabled(cue);
    async move {
        let started = Instant::now();
        let result = if on {
            player.play(cue, mic).await
        } else {
            Ok(None)
        };
        CueEnd {
            cue,
            played: on,
            took: started.elapsed(),
            waited: started.saturating_duration_since(trigger),
            result,
        }
    }
    .boxed_local()
}

/// One capture from its start until its outcome is known, for the metrics.
pub(super) struct CaptureFlow {
    pub(super) dictation: Dictation,
    source: &'static str,
    started: Instant,
    held: Option<Started>,
    hold_end: Option<&'static str>,
    held_for: Option<Duration>,
}

impl CaptureFlow {
    /// Records how the capture ended.
    pub(super) fn end(self, metrics: &Metrics, outcome: &CaptureOutcome) {
        let (flow, mut fields) = match outcome {
            CaptureOutcome::Accepted(_) | CaptureOutcome::Submitted(_) => {
                ("ok", json!({"source": self.source}))
            }
            CaptureOutcome::Cancelled { .. } => ("cancelled", json!({"source": self.source})),
            CaptureOutcome::Failed { error, .. } => (
                "failed",
                json!({"reason": error.kind(), "source": self.source}),
            ),
        };
        let route = match outcome.accepted() {
            Some((route, _)) => Some(route),
            None => self.held.as_ref().map(|held| held.route),
        };
        if let Some(route) = route {
            fields["route"] = json!(route.name());
        }
        metrics.metric(
            Event::CaptureFlow,
            flow,
            Some(self.started.elapsed()),
            fields,
        );
        if let Some(held) = self.held {
            metrics.metric(
                Event::HoldEnd,
                self.hold_end.unwrap_or("other"),
                Some(self.held_for.unwrap_or_else(|| held.at.elapsed())),
                json!({
                    "dictation": self.dictation.to_string(),
                    "action": held.action_name(),
                    "mode": held.mode.name(),
                }),
            );
        }
        if let Some(reason) = nothing_delivered(outcome) {
            metrics.metric(
                Event::WakeNothing,
                reason,
                None,
                json!({"dictation": self.dictation.to_string()}),
            );
        }
    }
}

/// Why a capture ended with nothing to deliver; `None` when something was.
fn nothing_delivered(outcome: &CaptureOutcome) -> Option<&'static str> {
    match outcome {
        CaptureOutcome::Accepted(request) => request.text.is_empty().then_some("empty"),
        // An empty submit still presses Enter.
        CaptureOutcome::Submitted(_) => None,
        CaptureOutcome::Cancelled { .. } => Some("cancelled"),
        CaptureOutcome::Failed { error, .. } => Some(error.kind()),
    }
}

impl<R, W, C> Engine<R, W, C>
where
    R: Recognizer + 'static,
    R::Session: 'static,
    W: WakeDetector,
    C: CuePlayer + 'static,
{
    fn not_ready(&self) -> CaptureError {
        CaptureError::NotReady {
            waited: READY_TIMEOUT,
            speech: self.speech.clone(),
        }
    }

    fn model_downloading(&self, percent: u8) -> CaptureError {
        CaptureError::ModelDownloading {
            speech: self.speech.clone(),
            percent,
        }
    }

    /// Records how the recognizer's connection ended and how long the wait for it took.
    fn ready_metric(&self, connection: (&str, Option<Duration>), started: Instant) {
        self.recorder.metric(
            Event::TranscriptionReady,
            connection.0,
            Some(connection.1.unwrap_or_else(|| started.elapsed())),
            json!({"entry": self.speech.name()}),
        );
    }

    /// Capture one command without a wake clip, writing target or dictation recovery path.
    pub async fn capture_control(
        &mut self,
        frames: &mut impl FrameSource,
        input: crate::control::CommandInput,
    ) -> crate::control::CommandCapture {
        use crate::control::CommandCapture;
        if self.listening == super::ListenState::Active {
            // The next `listen` skips every press so far, and with it a tap nobody was told of.
            while self.key.take().is_some() {}
            self.ignore_lost();
        }
        self.listening = super::ListenState::Stopped;
        self.finish_ending_cues(true).await;
        self.woke = None;
        self.held = Some(Started {
            press: 1,
            since: Some(input.since),
            route: CaptureRoute::Control,
            mode: crate::hold::KeyMode::Toggle,
            at: input.at,
            end: input.end,
            heard: self
                .wake_clip
                .iter()
                .filter(|queued| queued.order >= input.since)
                .copied()
                .collect(),
        });
        let keys = std::mem::replace(&mut self.key, input.keys);
        let settled = match self.capture(frames, None).await {
            Captured::Settled(settled) => settled,
            Captured::Finishing(step) => step.finish(frames.locked(), || self.end_capture()).await,
        };
        self.key = keys;
        match settled.outcome {
            CaptureOutcome::Accepted(request) => CommandCapture::Settled(request.text),
            CaptureOutcome::Submitted(confirmed) => {
                CommandCapture::Settled(confirmed.text().to_owned())
            }
            CaptureOutcome::Cancelled { dictated } => CommandCapture::Cancelled(dictated),
            CaptureOutcome::Failed {
                error,
                recoverable_text,
            } => CommandCapture::Failed(error, recoverable_text),
        }
    }

    /// Plays the wake cue while the recognizer connects, then takes the user's dictation until
    /// they end it, cancel it, or something fails. After [`WakeTrigger::Key`] a Hold key's release
    /// ends it, or a Stop or Toggle press, pasting what was said at once; no spoken phrase is an
    /// ending during a key capture, so only [`EngineHandle::cancel`] cancels one.
    ///
    /// Call after [`listen`](Self::listen) returned [`WakeTrigger::Capture`] or
    /// [`WakeTrigger::Key`]. Cancellation through [`EngineHandle::cancel`] applies to this call
    /// only. `window` is the app bound at wake, used only to choose a writing prompt; `None` when
    /// nothing was bound or this desktop names no app.
    ///
    /// Returns to listening once the outcome is settled. An accepted Paste or Write returns as soon
    /// as its recognizer is released: [`Finishing::finish`] turns its words into the text to deliver,
    /// and [`end_capture`](Self::end_capture) returns the engine to listening.
    /// Run within a [`tokio::task::LocalSet`] so the ending cue can continue during delivery.
    pub async fn capture(
        &mut self,
        frames: &mut impl FrameSource,
        window: Option<crate::host::WindowApp>,
    ) -> Captured<C> {
        self.writing_window = window;
        self.length_stop = super::LengthStop::No;
        self.ended.set(false);
        self.cancel.borrow_and_update();
        // An adapted detector hears quiet noise as speech; each capture's voice gate starts fresh.
        self.gate_vad = VadDetector::new();
        self.set_state(&EngineState::StartingCapture);
        let source = if frames.fed() { "file" } else { "microphone" };
        let started = Instant::now();
        let held = self.held.take();
        self.hold_end = None;
        self.held_for = None;
        let woke = self.woke.take().unwrap_or_else(|| Woke {
            at: started,
            dictation: self.recorder.begin(),
        });
        self.dictation = Some(woke.dictation.clone());
        if held.is_some() {
            self.recorder.metric(
                Event::HoldStart,
                "ok",
                None,
                json!({
                    "dictation": woke.dictation.to_string(),
                    "action": held.as_ref().map_or("dictate", Started::action_name),
                    "mode": held.as_ref().map_or("hold", |held| held.mode.name()),
                }),
            );
        }
        let route = held.as_ref().map(|held| held.route);
        let concluded = match self.start(frames, &woke, held.as_ref()).await {
            Ok(Ready {
                mut live,
                backlog,
                released,
                interrupted,
            }) => {
                let ended = if let Some(interruption) = interrupted {
                    let done = self
                        .recover_interruption(&mut live, interruption, backlog, None)
                        .await;
                    (done, Instant::now())
                } else {
                    self.drive(frames, &mut live, backlog, held.as_ref(), released)
                        .await
                };
                self.conclude_unlocked(frames, ended, Some(live), &woke.dictation, route)
                    .await
            }
            Err(ended) => {
                self.conclude_unlocked(frames, ended, None, &woke.dictation, route)
                    .await
            }
        };
        let flow = CaptureFlow {
            dictation: woke.dictation,
            source,
            started,
            held,
            hold_end: self.hold_end.take(),
            held_for: self.held_for.take(),
        };
        match concluded {
            Concluded::Settled(outcome) => {
                self.settle_presses(route, &outcome);
                self.release_capture();
                flow.end(&self.recorder.metrics(), &outcome);
                Captured::Settled(Settled {
                    outcome,
                    cleanup: std::mem::take(&mut self.cleanup),
                })
            }
            Concluded::Finishing { request, decided } => {
                let (cancel, cancelled) = FinishCancel::new();
                Captured::Finishing(Box::new(Finishing {
                    request,
                    decided,
                    rules: Rc::clone(&self.final_text_rules),
                    language: self.language,
                    writer: self.writer(cancelled),
                    cancel,
                    flow,
                }))
            }
        }
    }

    /// Ends a capture whose words are finished outside the engine: refuses the presses made since
    /// and opens the microphone. Call it as [`Finishing::finish`] ends, or before that to
    /// [`listen`](Self::listen) meanwhile.
    pub fn end_capture(&mut self) {
        self.refuse_presses();
        self.release_capture();
    }

    fn release_capture(&mut self) {
        self.ended.set(true);
        while self.ending_cues.try_join_next().is_some() {}
        if self.ending_cues.is_empty() {
            self.gate.set_enabled(true);
        }
        self.level.send_replace(0.0);
        self.set_state(&EngineState::Listening);
    }

    /// A future that plays `cue` unless it is switched off; `trigger` is when the event that
    /// called for the cue happened.
    pub(super) fn cue(
        &self,
        cue: Cue,
        mic: Mic,
        trigger: Instant,
    ) -> LocalBoxFuture<'static, CueEnd> {
        play_cue(&self.cues, self.cues_on, cue, mic, trigger)
    }

    pub(super) fn cue_metric(&self, event: Event, end: &CueEnd) {
        cue_metric(&self.recorder.metrics(), event, end, end.outcome());
    }

    /// Reports a cue that failed to play; the capture goes on without it.
    pub(super) fn cue_failed(&self, end: &CueEnd, then: &str) {
        if let Err(error) = &end.result {
            (self.notice)(&format!("{error} {then}"));
        }
    }

    /// The transcript a capture accumulates: during a hold every word is text, while a wake
    /// word's capture honours the spoken endings.
    fn capture_session(&self, held: bool) -> CaptureSession {
        if held {
            CaptureSession::without_endings()
        } else {
            CaptureSession::new(self.endings.clone(), self.pauses, self.scripts.clone())
        }
    }

    /// Plays the wake cue while the recognizer connects, then returns the open recognition, the
    /// frames that arrived meanwhile (after the cue for a wake word, from the press for a hold, which
    /// the user talks over), and when the hold's key came up in the meantime, if speech was already
    /// waiting and no Stop or Toggle press came first. A recognizer that loads a model on this
    /// computer is waited for as long as the load reads from disk, and refused as soon as it
    /// downloads.
    #[expect(
        clippy::too_many_lines,
        reason = "one select over every way the start can end"
    )]
    pub(super) async fn start(
        &mut self,
        frames: &mut impl FrameSource,
        woke: &Woke,
        held: Option<&Started>,
    ) -> Result<Ready<R::Session>, (Done, Instant)> {
        let started = Instant::now();
        let deadline = started + READY_TIMEOUT;
        let mut load = self.recognizer.loading();
        let loads_model = load.is_some();
        let recognizer = &self.recognizer;
        let mut connect = pin!(async move {
            let at = Instant::now();
            (recognizer.connect().await, at.elapsed())
        });
        let mic = if held.is_some() {
            Mic::Open
        } else {
            Mic::Muted
        };
        let mut wake_cue = self.cue(Cue::Wake, mic, woke.at);
        let mut session = None;
        let mut cue_ended = false;
        let mut backlog = held.map_or_else(Vec::new, |held| held.heard.clone());
        let mut released = None;
        let mut interrupted = None;
        let mut connection: (&str, Option<Duration>) = ("cancelled", None);
        let stop = loop {
            if interrupted.is_none()
                && let Some(error) = frames.failure().filter(interrupts_capture)
            {
                interrupted = Some(Interruption::new(error));
                take_interrupted_frames(frames, &mut backlog);
            }
            if interrupted.is_some() && session.is_some() {
                break None;
            }
            tokio::select! {
                biased;
                _ = self.cancel.changed() => break Some(Done::Stopped),
                end = &mut wake_cue, if !cue_ended && interrupted.is_none() => {
                    cue_ended = true;
                    // The cue engine does not restore a gate that was already off; resetting an open one drops the frames said over the cue.
                    if mic == Mic::Muted {
                        self.gate.set_enabled(true);
                    }
                    self.cue_metric(Event::ReadyCue, &end);
                    self.cue_failed(&end, "The capture continues.");
                }
                () = until((session.is_some() || !loads_model || interrupted.is_some()).then_some(deadline)) => break Some(Done::Failed(self.not_ready())),
                // Keep reading after release so a long load cannot fill the queue; the cutoff drops what follows.
                frame = frames.next(), if (cue_ended || held.is_some()) && interrupted.is_none() => match frame {
                    Ok(queued) if !held.is_some_and(|held| held.end.precedes(queued.order)) => backlog.push(queued),
                    Ok(_) => {}
                    Err(error) if interrupts_capture(&error) => interrupted = Some(Interruption::new(error)),
                    Err(error) => break Some(Done::Failed(error.into())),
                },
                () = self.key.over(held.map_or(0, |held| held.press)), if held.is_some_and(Started::holds) && released.is_none() && interrupted.is_none() => {
                    if let Some(held) = held
                        && let Err(error) = take_queued_before(frames, &held.end, &mut backlog)
                    {
                        if interrupts_capture(&error) {
                            interrupted = Some(Interruption::new(error));
                            continue;
                        }
                        break Some(Done::Failed(error.into()));
                    }
                    if held.is_some_and(|h|h.route==CaptureRoute::Control) || (woke.at.elapsed() >= MIN_HOLD && speaks(&backlog)) {
                        released = Some(Instant::now());
                    } else {
                        let (error, how) = released_early(woke.at);
                        self.hold_end = Some(how);
                        self.held_for = Some(woke.at.elapsed());
                        break Some(Done::Failed(error));
                    }
                }
                (result, took) = &mut connect, if session.is_none() => match result {
                    Ok(open) => {
                        connection = ("ok", Some(took));
                        session = Some(open);
                    }
                    Err(error) => {
                        connection = ("error", Some(took));
                        break Some(Done::Failed(error.into()));
                    }
                },
                percent = download_started(&mut load), if session.is_none() => {
                    connection = ("downloading", None);
                    break Some(Done::Failed(self.model_downloading(percent)));
                }
            }
            // A release not yet dealt with comes first, whichever branch the select saw first.
            let release_pending = released.is_none()
                && held.is_some_and(|held| held.holds() && self.key.is_over(held.press));
            if cue_ended && session.is_some() && !release_pending && interrupted.is_none() {
                break None;
            }
            if cue_ended && session.is_none() && loads_model {
                self.set_state(&EngineState::LoadingModel);
            }
        };
        let decided = Instant::now();
        self.ready_metric(connection, started);
        if let Some(mut done) = stop {
            if let Some(session) = session {
                session.cancel().await;
            }
            if let Some(interruption) = interrupted {
                let at = interruption.at;
                let outcome = if matches!(done, Done::Stopped) {
                    "cancelled"
                } else {
                    done = interruption.failed();
                    "unavailable"
                };
                self.interrupted_wait(&woke.dictation, at, outcome);
            }
            return Err((done, decided));
        }
        let Some(session) = session else {
            return Err((Done::Failed(self.not_ready()), decided));
        };
        // The capture loop takes this press first; until then its place already cuts the backlog.
        let ending = held.and_then(|held| self.ending_press(held));
        if ending.is_some() {
            released = None;
        }
        self.language = self.final_text_rules.language_hint;
        let buffers_audio = session.buffers_audio();
        let live = Live {
            session,
            dictation: woke.dictation.clone(),
            text: if held.is_some_and(|h| h.route == CaptureRoute::Control) {
                CaptureSession::control(&self.endings)
            } else {
                self.capture_session(held.is_some())
            },
            since: held.and_then(|h| h.since),
            partial: None,
            sent: Vec::new(),
            keep_sent: self.keeps_sent(buffers_audio),
            held: VecDeque::new(),
            speech_run: 0,
            relayed: false,
            speech: false,
            sent_audio: Duration::ZERO,
            sent_speech: None,
            decoded: None,
            voiced: 0,
            voice_at: None,
            unsent: Vec::new(),
            last_audio: Instant::now(),
            started: Instant::now(),
            last_words: Instant::now(),
            heard: Heard::default(),
            cues: FuturesUnordered::new(),
            release: held.map_or(Release::Over, |_| Release::Down),
            cutoff: ending
                .map(Cutoff::at)
                .or_else(|| held.map(|held| held.end.clone())),
            hold_route: held.map(|held| held.route),
            notice: None,
            submit_preview: None,
        };
        self.publish(&live);
        Ok(Ready {
            live,
            backlog,
            released,
            interrupted,
        })
    }

    /// Whether the frames sent are kept: for the recordings or a buffering recognizer.
    fn keeps_sent(&self, buffers_audio: bool) -> bool {
        self.recorder.kinds().audio || buffers_audio
    }
}
