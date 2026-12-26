//! Settling a capture's outcome: the ending cue, the final text and the submit.

use std::rc::Rc;

use serde_json::json;
use tokio::time::Instant;

use super::interrupt::interrupts_capture;
use super::live::{CueEnd, Done, Live, cue_metric, recoverable};
use super::{CaptureOutcome, CuePlayer, Engine, EngineState, FrameSource, WakeDetector, cue_name};
use crate::capture::{CaptureRequest, CaptureRoute, QuietWindow, has_words};
use crate::cues::{Cue, Mic};
use crate::metrics::{Dictation, Event};
use crate::recognizer::{Recognizer, RecognizerSession};
use crate::replacements;
use crate::style::{self, Style};
use crate::writing::Writing;

impl<R, W, C> Engine<R, W, C>
where
    R: Recognizer + 'static,
    R::Session: 'static,
    W: WakeDetector,
    C: CuePlayer + 'static,
{
    /// Plays the cue that ends a capture; false when the user cancelled while it played.
    async fn end_cue(&mut self, cue: Cue, decided: Instant) -> bool {
        let started = Instant::now();
        let played = self.cue(cue, Mic::Muted, decided);
        tokio::select! {
            biased;
            _ = self.cancel.changed() => {
                self.recorder.metric(
                    Event::EndCue,
                    "cancelled",
                    Some(started.elapsed()),
                    json!({"cue": cue_name(cue)}),
                );
                false
            }
            end = played => {
                self.cue_metric(Event::EndCue, &end);
                self.cue_failed(&end, "The capture continues.");
                true
            }
        }
    }

    /// Plays the cue that ends the capture, releases the recognizer and settles the outcome.
    pub(super) async fn conclude(
        &mut self,
        done: Done,
        decided: Instant,
        live: Option<Live<R::Session>>,
        dictation: &Dictation,
        route: Option<CaptureRoute>,
    ) -> CaptureOutcome {
        let (session, sent, recoverable_text) = match live {
            // Dropping the rest stops any cue still playing.
            Some(live) => (Some(live.session), live.sent, recoverable(&live.text)),
            None => (None, Vec::new(), None),
        };
        if !sent.is_empty() {
            self.recorder
                .speech(dictation, sent.as_flattened().to_vec());
        }
        let outcome = match done {
            Done::Stopped => {
                if let Some(session) = session {
                    session.cancel().await;
                }
                CaptureOutcome::Cancelled {
                    dictated: recoverable_text,
                }
            }
            Done::NeverMind(dictated) => {
                self.gate.set_enabled(false);
                self.end_with(Cue::Cancelled, decided, session, false).await;
                CaptureOutcome::Cancelled { dictated }
            }
            Done::Failed(error) => {
                let outcome = CaptureOutcome::Failed {
                    error,
                    recoverable_text,
                };
                if route != Some(CaptureRoute::Control) && outcome.heard_nothing() {
                    // The user may press again at once, so the cue holds nothing up, and a press
                    // already waiting keeps the microphone open.
                    if !self.key.hold_waits() {
                        self.gate.set_enabled(false);
                        self.play_ending_cue(Cue::Error, decided);
                    }
                    if let Some(session) = session {
                        session.cancel().await;
                    }
                } else {
                    self.gate.set_enabled(false);
                    self.end_with(Cue::Error, decided, session, false).await;
                }
                outcome
            }
            Done::Accepted(request) => {
                self.gate.set_enabled(false);
                if self.end_with(Cue::Accepted, decided, session, true).await {
                    self.finish_transcript(CaptureOutcome::Accepted(request), decided)
                        .await
                } else {
                    CaptureOutcome::cancelled_with(request.text)
                }
            }
            // A submit is prepared inside the capture, before its confirmation.
            Done::Prepare(_) => {
                CaptureOutcome::cancelled_with(recoverable_text.unwrap_or_default())
            }
        };
        self.recorder.text(
            dictation,
            match &outcome {
                CaptureOutcome::Accepted(request) => {
                    format!("accepted ({}): {}", request.route.name(), request.text)
                }
                CaptureOutcome::Cancelled { .. } => "cancelled".to_owned(),
                CaptureOutcome::Failed { error, .. } => format!("failed: {error}"),
            },
        );
        outcome
    }

    async fn finish_transcript(
        &mut self,
        outcome: CaptureOutcome,
        decided: Instant,
    ) -> CaptureOutcome {
        let outcome = match outcome {
            CaptureOutcome::Accepted(mut request)
                if matches!(request.route, CaptureRoute::Paste | CaptureRoute::Write) =>
            {
                request.text = self.format_final_text(request.text);
                CaptureOutcome::Accepted(request)
            }
            other => other,
        };
        match outcome {
            CaptureOutcome::Accepted(request) if request.route == CaptureRoute::Write => {
                self.write(request.text).await
            }
            CaptureOutcome::Accepted(request) if request.route == CaptureRoute::Paste => {
                let outcome = if self.cleans_dictation(&request.text) {
                    self.clean(request, decided).await
                } else {
                    CaptureOutcome::Accepted(request)
                };
                match outcome {
                    CaptureOutcome::Accepted(mut request) => {
                        request.text = self.style_text(request.text);
                        CaptureOutcome::Accepted(request)
                    }
                    other => other,
                }
            }
            outcome => outcome,
        }
    }

    /// Plays `cue` while releasing `session`: closed when the capture was accepted, cancelled
    /// otherwise. Accepted captures wait only for release; the cue keeps playing independently.
    async fn end_with(
        &mut self,
        cue: Cue,
        decided: Instant,
        session: Option<R::Session>,
        close: bool,
    ) -> bool {
        let release = async {
            match session {
                Some(session) if close => session.close().await,
                Some(session) => session.cancel().await,
                None => {}
            }
        };
        if !close {
            let (completed, ()) = tokio::join!(self.end_cue(cue, decided), release);
            return completed;
        }
        self.play_ending_cue(cue, decided);
        tokio::pin!(release);
        tokio::select! {
            biased;
            _ = self.cancel.changed() => {
                release.await;
                false
            }
            () = &mut release => true,
        }
    }

    /// Plays `cue` on its own until it ends or the next capture cuts it short, then opens the
    /// microphone if the engine is listening.
    fn play_ending_cue(&mut self, cue: Cue, decided: Instant) {
        while self.ending_cues.try_join_next().is_some() {}
        let played = self.cue(cue, Mic::Muted, decided);
        let metrics = self.recorder.metrics();
        let notice = Rc::clone(&self.notice);
        let mut cancel = self.cancel.clone();
        let gate = self.gate.clone();
        let state = self.state.clone();
        let cues = Rc::clone(&self.cues);
        self.ending_cues.spawn_local(async move {
            {
                let called = std::time::Instant::now();
                let started = Instant::now();
                tokio::pin!(played);
                tokio::select! {
                    biased;
                    _ = cancel.changed() => {
                        let end = CueEnd {
                            cue,
                            played: true,
                            took: started.elapsed(),
                            waited: started.saturating_duration_since(decided),
                            result: Ok(cues.timing_since(called)),
                        };
                        cue_metric(&metrics, Event::EndCue, &end, "cancelled");
                    }
                    end = &mut played => {
                        let outcome = if end.result.is_ok() { "ok" } else { "error" };
                        cue_metric(&metrics, Event::EndCue, &end, outcome);
                        if let Err(error) = end.result {
                            notice(&format!("{error} The capture continues."));
                        }
                    }
                }
            }
            if *state.borrow() == EngineState::Listening {
                gate.set_enabled(true);
            }
        });
    }

    /// Whether there are words to send through the configured cleanup model.
    pub(super) fn cleans_dictation(&self, text: &str) -> bool {
        self.writing.as_ref().is_some_and(Writing::clean_dictation) && has_words(text)
    }

    /// Cleans an armed submit before its confirmation is published, so that confirmation is the
    /// text that will be sent. A cancel sends nothing. `decided` is the dictation final, where
    /// the 3 s limit starts.
    pub(super) async fn prepare_submit(
        &mut self,
        frames: &mut impl FrameSource,
        live: &mut Live<R::Session>,
        request: CaptureRequest,
        decided: Instant,
    ) -> Option<Done> {
        match self.clean(request, decided).await {
            CaptureOutcome::Cancelled { .. } => Some(Done::Stopped),
            CaptureOutcome::Failed { error, .. } => Some(Done::Failed(error)),
            CaptureOutcome::Accepted(cleaned) => {
                if let Some(error) = frames.failure().filter(interrupts_capture) {
                    return Some(self.interrupt(frames, live, error, Vec::new(), None).await);
                }
                if let Some(pending) = live.text.pending_mut() {
                    pending.text = self.style_text(cleaned.text);
                    // The pause is the confirmation of this text, so it starts now. Time spent
                    // cleaning does not count toward it.
                    if matches!(pending.window, QuietWindow::CountingDown { .. }) {
                        pending.window = QuietWindow::CountingDown {
                            since: Instant::now(),
                        };
                    }
                }
                self.arm_pending(live);
                self.publish(live);
                None
            }
        }
    }

    /// Applies local rules before cleanup, writing or a submit's confirmation.
    pub(super) fn format_final_text(&self, text: String) -> String {
        let rules = &self.final_text_rules;
        let context = replacements::AppContext {
            window: self.writing_window.as_ref(),
            apps: &rules.apps,
        };
        let formatted = replacements::format_final(
            text,
            &rules.replacements,
            rules.numbers_as_digits,
            rules.spoken,
            self.language,
            &rules.words,
            &context,
        );
        if formatted.rewritten > 0 {
            self.recorder.metric(
                Event::Numbers,
                "ok",
                None,
                json!({"count": formatted.rewritten}),
            );
        }
        formatted.text
    }

    pub(super) fn style_text(&self, text: String) -> String {
        let style = self.final_text_rules.style;
        if style == Style::AsSaid {
            text
        } else {
            style::apply(&text, style, self.language)
        }
    }
}
