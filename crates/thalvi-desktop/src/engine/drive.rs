//! The capture loop and the recognizer's events.

use futures_util::stream::StreamExt;
use serde_json::{Value, json};
use tokio::time::Instant;

use super::interrupt::{interrupts_capture, take_interrupted_frames};
use super::live::{
    Done, Interruption, Live, LivePreview, QuietEnding, Release, Started, Step, idle_error,
};
use super::submit_preview::{Presentation, PreviewError};
use super::{CaptureError, CuePlayer, Engine, FrameSource, WakeDetector, until};
use crate::capture::{
    CaptureRequest, CaptureRoute, EndingSource, FinalStep, PartialStep, PendingEnding, QuietWindow,
    has_words,
};
use crate::cues::{Cue, Mic};
use crate::frame::Queued;
use crate::metrics::Event;
use crate::recognizer::{Recognizer, RecognizerError, RecognizerEvent, RecognizerSession};

impl<R, W, C> Engine<R, W, C>
where
    R: Recognizer + 'static,
    R::Session: 'static,
    W: WakeDetector,
    C: CuePlayer + 'static,
{
    /// Sends frames buffered while connecting and any hold release that happened before ready.
    async fn start_drive(
        &mut self,
        frames: &mut impl FrameSource,
        live: &mut Live<R::Session>,
        mut backlog: Vec<Queued>,
        held: Option<&Started>,
        released: Option<Instant>,
    ) -> Option<Done> {
        if let Some(error) = frames.failure().filter(interrupts_capture) {
            take_interrupted_frames(frames, &mut backlog);
            return Some(
                self.recover_interruption(live, Interruption::new(error), backlog, None)
                    .await,
            );
        }
        for queued in backlog {
            if let Err(stop) = self.on_frame(frames, live, &queued).await {
                return Some(stop.into());
            }
        }
        if let Some(error) = frames.failure().filter(interrupts_capture) {
            return Some(self.interrupt(frames, live, error, Vec::new(), None).await);
        }
        if let (Some(at), Some(held)) = (released, held) {
            self.held_for = Some(at.duration_since(held.at));
            if Self::gate_failed(live) {
                return Some(self.no_voice());
            }
            if let Err(stop) = self.end_input(live).await {
                return Some(stop.into());
            }
            self.streaming_hold_released(live);
        }
        None
    }

    fn on_preview(live: &mut Live<R::Session>, presentation: Presentation) -> Option<Done> {
        match presentation {
            Presentation::Shown => {
                if let Some(pending) = live.text.pending_mut()
                    && matches!(pending.window, QuietWindow::CountingDown { .. })
                {
                    pending.window = QuietWindow::CountingDown {
                        since: Instant::now(),
                    };
                }
                None
            }
            Presentation::Failed(error) => Some(Done::Failed(error.into())),
            Presentation::Waiting => None,
        }
    }

    /// Runs the capture until it ends.
    pub(super) async fn drive(
        &mut self,
        frames: &mut impl FrameSource,
        live: &mut Live<R::Session>,
        backlog: Vec<Queued>,
        held: Option<&Started>,
        released: Option<Instant>,
    ) -> (Done, Instant) {
        if let Some(done) = self
            .start_drive(frames, live, backlog, held, released)
            .await
        {
            return (done, Instant::now());
        }
        let mut key_open = true;
        loop {
            // The biased branches are polled in order; spending budget lets the later ones and the timers run even if one stays ready.
            tokio::task::consume_budget().await;
            let watchdog = live.mic_watchdog();
            let tail = live.tail();
            // A buffered upload's wait is bounded by its own final wait, not the capture limit.
            let uploading = tail.is_some() && live.session.buffers_audio();
            let preview_deadline = live.submit_preview.as_ref().and_then(LivePreview::deadline);
            let quiet_at = live.quiet_at(self.pauses);
            // A settled upload has no further transcript to answer; its ending, if any, waits on
            // its own pause instead of the recognizer channel.
            let poll_events = !matches!(live.release, Release::Answered);
            let preview_watch = live.submit_preview.as_mut().map(|p| &mut p.watch);
            let step = tokio::select! {
                biased;
                _ = self.cancel.changed() => Step::Cancel,
                changed = self.key.changed(), if key_open => Step::Key(changed.is_ok()),
                // Inline, so the branch is ready only when the overlay reports a change.
                preview = async move {
                    let Some(watch) = preview_watch else { return std::future::pending().await };
                    let unavailable = Presentation::Failed(PreviewError::Unavailable);
                    watch.changed().await.map_or(unavailable, |()| *watch.borrow_and_update())
                } => Step::Preview(preview),
                seen = live.session.next_observation(), if poll_events => {
                    match seen.map(|seen| live.observe(seen)).transpose() {
                        Some(event) => Step::Event(event),
                        None => Step::Decoded,
                    }
                }
                frame = frames.next() => Step::Frame(frame),
                Some(end) = live.cues.next() => Step::Cue(end),
                () = until(quiet_at) => Step::Quiet,
                () = until(preview_deadline) => Step::PreviewTimeout,
                () = until(watchdog) => Step::Silent,
                () = until(tail) => Step::Tail,
                () = tokio::time::sleep_until(live.last_words + self.limits.idle()), if !live.session.buffers_audio() => Step::Idle,
                () = tokio::time::sleep_until(live.started + self.limits.max()), if !uploading => Step::TooLong,
            };
            if !matches!(step, Step::Cancel | Step::Key(_))
                && let Some(error) = frames.failure().filter(interrupts_capture)
            {
                let (queued, event) = match step {
                    Step::Frame(Ok(frame)) => (vec![frame], None),
                    Step::Event(event) => (Vec::new(), Some(event)),
                    _ => (Vec::new(), None),
                };
                let done = self.interrupt(frames, live, error, queued, event).await;
                return (done, Instant::now());
            }
            let done = match step {
                Step::Cancel => Some(Done::Stopped),
                Step::Preview(presentation) => Self::on_preview(live, presentation),
                Step::PreviewTimeout => Some(Done::Failed(PreviewError::Unavailable.into())),
                Step::Event(event) => self.on_event(live, held, event),
                Step::Decoded => None,
                Step::Frame(Err(error)) if interrupts_capture(&error) => {
                    Some(self.interrupt(frames, live, error, Vec::new(), None).await)
                }
                Step::Frame(Err(error)) => Some(Done::Failed(error.into())),
                Step::Frame(Ok(queued)) => match self.on_frame(frames, live, &queued).await {
                    Ok(done) => done,
                    Err(failed) => Some(failed.into()),
                },
                Step::Cue(end) => {
                    live.last_audio = Instant::now();
                    self.cue_metric(Event::Cue, &end);
                    self.cue_failed(&end, "The capture continues.");
                    None
                }
                Step::Quiet => match Self::quiet_allowed(live) {
                    Ok(()) => self.on_quiet(live.take_quiet_ending()),
                    Err(held) => held,
                },
                Step::Silent => Some(Done::Failed(CaptureError::MicStopped)),
                Step::Idle => Some(Done::Failed(idle_error(
                    self.limits.idle(),
                    &live.text,
                    self.ending_listener,
                    live.is_hold(),
                ))),
                Step::TooLong => Some(Done::Failed(CaptureError::TooLong(self.limits.max()))),
                Step::Tail => self.on_tail(live, held),
                Step::Key(open) => {
                    key_open = open;
                    self.on_key(live, held, frames).await
                }
            };
            if let Some(done) = done {
                let Done::Prepare(request) = done else {
                    return (done, Instant::now());
                };
                // `decided` is the dictation final. The confirmation shows whatever this returns.
                let decided = Instant::now();
                if let Some(done) = self.prepare_submit(frames, live, request, decided).await {
                    return (done, decided);
                }
            }
        }
    }

    /// Ends a released hold: at once, or after the recognizer behind it catches up.
    pub(super) fn on_tail(
        &mut self,
        live: &mut Live<R::Session>,
        held: Option<&Started>,
    ) -> Option<Done> {
        if live.extend_release_for_backlog() {
            self.publish(live);
            return None;
        }
        match live.release {
            _ if live.hold_route == Some(CaptureRoute::Control)
                && (live.session.behind() || live.partial.as_deref().is_some_and(has_words)) =>
            {
                Some(Done::Failed(CaptureError::Recognizer(
                    RecognizerError::said("Recognition timed out."),
                )))
            }
            _ if live.session.buffers_audio() => Some(if Self::gate_failed(live) {
                self.no_voice()
            } else {
                Done::Failed(CaptureError::Recognizer(RecognizerError::said(
                    "The speech server took too long to transcribe this capture. Nothing was delivered.",
                )))
            }),
            release => {
                let done = self.finish_hold(live, held);
                if let Release::Behind(at) = release {
                    self.release_waited(live, at, &done);
                }
                Some(done)
            }
        }
    }

    fn on_event(
        &mut self,
        live: &mut Live<R::Session>,
        held: Option<&Started>,
        event: Result<RecognizerEvent, RecognizerError>,
    ) -> Option<Done> {
        if Self::gate_failed(live) && event.is_ok() {
            return None;
        }
        match event {
            Err(error) => Some(Done::Failed(error.into())),
            Ok(RecognizerEvent::Ended) => {
                let released = live.released()?;
                if live.session.behind() {
                    return None;
                }
                if matches!(live.release, Release::Behind(_)) {
                    self.release_caught_up(live, released);
                }
                Some(self.hold_done(live, held))
            }
            Ok(RecognizerEvent::Partial(text)) => {
                if has_words(&text) {
                    live.last_words = Instant::now();
                    if !std::mem::replace(&mut live.heard.words_came, true) {
                        self.lag(Event::PartialLag, live.heard.first.take());
                    }
                }
                self.on_partial(live, text);
                None
            }
            Ok(RecognizerEvent::Final(text)) => {
                if let Some(language) = live.session.language() {
                    self.language = Some(language);
                }
                if has_words(&text) {
                    live.last_words = Instant::now();
                    self.lag(Event::FinalLag, live.heard.last.take());
                }
                let done = self.on_final(live, &text);
                // A wake capture's upload ends with this final. An armed submit or task goes
                // through the same pending ending as any other recognizer; paste and write, and
                // every hold, still end here.
                let settled_upload = held.is_none()
                    && live.session.buffers_audio()
                    && matches!(live.release, Release::Tail(_))
                    && live.text.pending().is_some_and(|pending| {
                        matches!(pending.route, CaptureRoute::Submit | CaptureRoute::Task)
                    });
                if settled_upload {
                    live.release = Release::Answered;
                    return done;
                }
                done.or_else(|| {
                    let released = live.released()?;
                    // A final covers one stretch of speech. While the recognizer has audio from
                    // before the release left, this one is not the hold's last word.
                    if live.session.behind() {
                        return None;
                    }
                    if matches!(live.release, Release::Behind(_)) {
                        self.release_caught_up(live, released);
                    }
                    Some(self.hold_done(live, held))
                })
            }
        }
    }

    /// Records how long after `since` the recognizer answered, when speech was heard since.
    pub(super) fn lag(&self, event: Event, since: Option<Instant>) {
        if let Some(since) = since {
            self.recorder
                .metric(event, "ok", Some(since.elapsed()), Value::Null);
        }
    }

    fn queue_cue(&self, live: &Live<R::Session>, cue: Cue) {
        live.cues.push(self.cue(cue, Mic::Muted, Instant::now()));
    }

    /// A buffering recognizer's previews are shown only: its capture ends at the pause and the
    /// final is checked for endings.
    pub(super) fn on_partial(&self, live: &mut Live<R::Session>, text: String) {
        if has_words(&text) {
            live.notice = None;
        }
        let step = if live.session.buffers_audio() {
            PartialStep::Unchanged
        } else {
            live.text.on_partial(&text)
        };
        live.partial = Some(text).filter(|text| !text.trim().is_empty());
        if step == PartialStep::Cancelled {
            live.submit_preview = None;
            self.ending_state("partial_cancelled");
            self.queue_cue(live, Cue::Cancelled);
        }
        self.publish(live);
    }

    pub(super) fn on_final(&mut self, live: &mut Live<R::Session>, text: &str) -> Option<Done> {
        self.recorder
            .text(&live.dictation, format!("heard: {text}"));
        live.partial = None;
        if has_words(text) {
            live.notice = None;
        }
        let now = Instant::now();
        let step = live.text.on_final(text, now, live.speech);
        match step {
            Err(full) => return Some(Done::Failed(full.into())),
            Ok(FinalStep::Cancelled { dictated }) => return Some(Done::NeverMind(dictated)),
            Ok(FinalStep::Continue { cancelled_pending }) => {
                if cancelled_pending {
                    live.submit_preview = None;
                    self.ending_state("final_cancelled");
                    self.queue_cue(live, Cue::Cancelled);
                }
            }
            Ok(FinalStep::Armed(pending)) => {
                if let Some(done) = self.on_armed(live, pending) {
                    return Some(done);
                }
            }
        }
        self.publish(live);
        None
    }

    /// Takes an ending a final or a partial armed: a submit's text is formatted, held frames are
    /// dropped, and the ending is cleaned or announced.
    pub(super) fn on_armed(
        &self,
        live: &mut Live<R::Session>,
        mut pending: PendingEnding,
    ) -> Option<Done> {
        live.submit_preview = None;
        // A submit's confirmation shows its formatted text, which is sent as shown.
        let cleans_before_confirm = if pending.route == CaptureRoute::Submit {
            pending.text = self.format_final_text(std::mem::take(&mut pending.text));
            let cleans = self.cleans_dictation(&pending.text);
            if !cleans {
                pending.text = self.style_text(pending.text);
            }
            if let Some(stored) = live.text.pending_mut() {
                stored.text.clone_from(&pending.text);
            }
            cleans
        } else {
            false
        };
        if live.relayed {
            live.relayed = false;
            live.held.clear();
            live.speech_run = 0;
        }
        live.last_audio = Instant::now();
        // A submit is cleaned before its confirmation is shown.
        if cleans_before_confirm {
            return Some(Done::Prepare(CaptureRequest {
                route: pending.route,
                text: pending.text,
            }));
        }
        self.arm_pending(live);
        None
    }

    /// Whether a quiet ending may be taken: a waiting Submit preview holds it (`Err(None)`), and
    /// a failed one ends the capture instead.
    fn quiet_allowed(live: &Live<R::Session>) -> Result<(), Option<Done>> {
        match live
            .submit_preview
            .as_ref()
            .map(|preview| *preview.watch.borrow())
        {
            None | Some(Presentation::Shown) => Ok(()),
            Some(Presentation::Waiting) => Err(None),
            Some(Presentation::Failed(error)) => Err(Some(Done::Failed(error.into()))),
        }
    }

    fn on_quiet(&self, ending: QuietEnding) -> Option<Done> {
        let request = ending.request?;
        self.ending_state(if ending.without_ending {
            "accepted_without_ending"
        } else {
            "accepted"
        });
        if let Some(pause) = ending.pause {
            self.recorder
                .metric(Event::EndingPause, "ok", Some(pause), Value::Null);
        }
        Some(Done::Accepted(request))
    }

    pub(super) fn ending_state(&self, outcome: &str) {
        self.recorder
            .metric(Event::EndingState, outcome, None, Value::Null);
    }

    /// Records and announces an armed ending. The caller publishes afterwards.
    pub(super) fn arm_pending(&self, live: &mut Live<R::Session>) {
        let Some(pending) = live.text.pending() else {
            live.submit_preview = None;
            return;
        };
        let route = pending.route;
        let window = pending.window;
        let without_ending = pending.without_ending;
        let source = pending.source;
        live.submit_preview =
            (route == CaptureRoute::Submit).then(|| LivePreview::new(Instant::now()));
        let outcome = match (window, without_ending) {
            (QuietWindow::WaitingForQuiet, false) => "waiting_for_quiet",
            (QuietWindow::WaitingForQuiet, true) => "waiting_for_quiet_without_ending",
            (QuietWindow::CountingDown { .. }, false) => "pending",
            (QuietWindow::CountingDown { .. }, true) => "pending_without_ending",
        };
        self.recorder.metric(
            Event::EndingState,
            outcome,
            None,
            json!({"source": match source {
                EndingSource::Partial => "partial",
                EndingSource::Final => "final",
            }}),
        );
        self.queue_cue(live, Cue::Provisional);
    }
}
