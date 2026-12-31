//! Recovering the words of a capture whose microphone was interrupted.

use std::pin::pin;
use std::sync::Arc;

use futures_util::future::FutureExt;
use serde_json::json;
use tokio::time::Instant;

use super::live::{Done, Interruption, Live, Release, Stop};
use super::{CaptureOutcome, CuePlayer, Engine, FrameSource, WakeDetector, until};
use crate::audio::AudioError;
use crate::capture::{CaptureRoute, has_words};
use crate::frame::Queued;
use crate::metrics::{Dictation, Event};
use crate::recognizer::{Recognizer, RecognizerError, RecognizerEvent, RecognizerSession};

pub(super) fn take_interrupted_frames(frames: &mut impl FrameSource, queued: &mut Vec<Queued>) {
    while let Some(Ok(frame)) = frames.next().now_or_never() {
        queued.push(frame);
    }
}

/// Which interruptions still owe words the recognizer has not returned.
pub(super) fn interrupts_capture(error: &AudioError) -> bool {
    matches!(
        error,
        AudioError::DeviceLost
            | AudioError::DeviceChanged
            | AudioError::Dropped
            | AudioError::Stalled
            | AudioError::StreamFailed(_)
            | AudioError::ScreenLocked
    )
}

impl<R, W, C> Engine<R, W, C>
where
    R: Recognizer + 'static,
    R::Session: 'static,
    W: WakeDetector,
    C: CuePlayer + 'static,
{
    /// Records an interrupted capture's recovery apart from model latency.
    pub(super) fn interrupted_wait(&self, dictation: &Dictation, at: Instant, outcome: &str) {
        self.recorder.metric(
            Event::InterruptedWait,
            outcome,
            Some(at.elapsed()),
            json!({"dictation": dictation.to_string()}),
        );
    }

    pub(super) async fn interrupt(
        &mut self,
        frames: &mut impl FrameSource,
        live: &mut Live<R::Session>,
        error: AudioError,
        mut queued: Vec<Queued>,
        event: Option<Result<RecognizerEvent, RecognizerError>>,
    ) -> Done {
        let interruption = Interruption::new(error);
        take_interrupted_frames(frames, &mut queued);
        self.recover_interruption(live, interruption, queued, event)
            .await
    }

    /// Retires ending actions before replaying audio and keeping any remaining finals.
    pub(super) async fn recover_interruption(
        &mut self,
        live: &mut Live<R::Session>,
        interruption: Interruption,
        queued: Vec<Queued>,
        event: Option<Result<RecognizerEvent, RecognizerError>>,
    ) -> Done {
        live.text.keep_finals();
        live.submit_preview = None;
        live.cues.clear();
        self.publish(live);
        let at = interruption.at;
        let (done, outcome) = match self.drain_interrupted(live, queued, event).await {
            Ok(outcome) => (interruption.failed(), outcome),
            Err(Stop::Cancelled) => (Done::Stopped, "cancelled"),
            Err(Stop::Failed(_)) => (interruption.failed(), "error"),
        };
        self.interrupted_wait(&live.dictation, at, outcome);
        done
    }

    /// Settles a capture that ended. A screen that locks before an accepted one is handed on stops
    /// what is left of it, as a cancel does, and keeps its words.
    pub(super) async fn conclude_unlocked(
        &mut self,
        frames: &mut impl FrameSource,
        (done, decided): (Done, Instant),
        live: Option<Live<R::Session>>,
        dictation: &Dictation,
        route: Option<CaptureRoute>,
    ) -> CaptureOutcome {
        let accepted = matches!(done, Done::Accepted(_));
        let cancel = Arc::clone(&self.cancel_tx);
        let mut concluded = pin!(self.conclude(done, decided, live, dictation, route));
        tokio::select! {
            biased;
            outcome = &mut concluded => return outcome,
            () = frames.locked(), if accepted => {}
        }
        cancel.send_modify(|count| *count = count.wrapping_add(1));
        match concluded.await {
            CaptureOutcome::Cancelled { dictated } => CaptureOutcome::Failed {
                error: AudioError::ScreenLocked.into(),
                recoverable_text: dictated,
            },
            outcome => outcome,
        }
    }

    /// Drains the mic and retains the last words under the backend's usual release rules.
    async fn drain_interrupted(
        &mut self,
        live: &mut Live<R::Session>,
        queued: Vec<Queued>,
        mut event: Option<Result<RecognizerEvent, RecognizerError>>,
    ) -> Result<&'static str, Stop> {
        if self.cancel.changed().now_or_never().is_some() {
            return Err(Stop::Cancelled);
        }
        if matches!(live.release, Release::Answered) {
            return Ok("answered");
        }
        let streaming = !live.session.buffers_audio();
        if live.released().is_none() {
            match event.take() {
                Some(Ok(RecognizerEvent::Final(text))) => self.keep_interrupted_final(live, &text),
                Some(Ok(RecognizerEvent::Partial(text))) if streaming => {
                    self.on_partial(live, text);
                }
                _ => {}
            }
            self.drain_interrupted_audio(live, queued).await?;
            if Self::gate_failed(live) {
                self.no_voice();
                return Ok("silence");
            }
            self.end_input(live).await?;
        }
        let outcome = loop {
            let tail = live.tail();
            let next = tokio::select! {
                biased;
                _ = self.cancel.changed() => return Err(Stop::Cancelled),
                () = until(tail) => {
                    if live.extend_release_for_backlog() {
                        self.publish(live);
                        continue;
                    }
                    break "bound";
                }
                event = async {
                    match event.take() {
                        Some(event) => event,
                        None => live.session.next_event().await,
                    }
                } => event,
            };
            match next {
                Ok(RecognizerEvent::Final(text)) => {
                    self.keep_interrupted_final(live, &text);
                    if live.session.final_completes_input() {
                        break "final";
                    }
                }
                Ok(RecognizerEvent::Ended) if !live.session.behind() => break "ended",
                Ok(RecognizerEvent::Partial(text)) if streaming => self.on_partial(live, text),
                Ok(RecognizerEvent::Partial(_) | RecognizerEvent::Ended) => {}
                Err(error) => return Err(Stop::Failed(error.into())),
            }
        };
        if streaming {
            let _ = self.keep_released_partial(live);
        }
        Ok(outcome)
    }

    fn keep_interrupted_final(&mut self, live: &mut Live<R::Session>, text: &str) {
        if let Some(language) = live.session.language() {
            self.language = Some(language);
        }
        if has_words(text) {
            self.lag(Event::FinalLag, live.heard.last.take());
        }
        let _ = self.on_final(live, text);
    }

    async fn drain_interrupted_audio(
        &mut self,
        live: &mut Live<R::Session>,
        queued: Vec<Queued>,
    ) -> Result<(), Stop> {
        let held: Vec<_> = live.held.drain(..).collect();
        self.send(live, &held).await?;
        for frame in queued {
            if live.after_release(frame.order) {
                continue;
            }
            let now = Instant::now();
            let speech = self.vad.speech(&frame.frame, false);
            if speech {
                live.heard.spoke = true;
                live.heard.last = Some(now);
            }
            if Self::gate_failed(live) {
                self.buffer_voice(live, &frame.frame, now).await?;
            } else {
                self.send(live, std::slice::from_ref(&frame.frame)).await?;
            }
        }
        Ok(())
    }
}
