//! The dictation key during a capture and the end of a hold.

use futures_util::future::FutureExt;
use serde_json::json;
use tokio::time::Instant;

use super::interrupt::interrupts_capture;
use super::live::{Done, Live, Release, Started};
use super::{
    CaptureError, CaptureOutcome, CuePlayer, Engine, Feedback, FrameSource, ListenState, MIN_HOLD,
    RELEASE_BOUND_NOTE, VOICE_FRAMES, WakeDetector,
};
use crate::audio::AudioError;
use crate::capture::{CaptureRequest, CaptureRoute, has_words};
use crate::frame::{Order, Queued};
use crate::hold::{Cutoff, KeyMode, Press, Refusal};
use crate::metrics::Event;
use crate::recognizer::{Recognizer, RecognizerSession};

/// Takes frames published before release, including one that arrived after the last pending poll.
pub(super) fn take_queued_before(
    frames: &mut impl FrameSource,
    cutoff: &Cutoff,
    backlog: &mut Vec<Queued>,
) -> Result<(), AudioError> {
    while let Some(next) = frames.next().now_or_never() {
        let queued = next?;
        if cutoff.precedes(queued.order) {
            break;
        }
        backlog.push(queued);
    }
    Ok(())
}

impl<R, W, C> Engine<R, W, C>
where
    R: Recognizer + 'static,
    R::Session: 'static,
    W: WakeDetector,
    C: CuePlayer + 'static,
{
    /// Whether a buffered capture has too little voice to justify a whole-clip call.
    pub(super) fn gate_failed<S: RecognizerSession>(live: &Live<S>) -> bool {
        live.session.buffers_audio() && live.voiced < VOICE_FRAMES
    }

    /// Records why a whole-clip call was skipped, and ends the capture with no words.
    pub(super) fn no_voice(&mut self) -> Done {
        self.recorder
            .metric(Event::RecognitionSkipped, "silence", None, json!({}));
        self.hold_end = Some("empty");
        Done::Failed(CaptureError::NothingHeard)
    }

    /// Ends a released hold with the text the recognizer has.
    pub(super) fn hold_done(
        &mut self,
        live: &mut Live<R::Session>,
        held: Option<&Started>,
    ) -> Done {
        if Self::gate_failed(live) {
            return self.no_voice();
        }
        if held.is_none()
            && let Some(pending) = live.text.pending()
        {
            Done::Accepted(CaptureRequest {
                route: pending.route,
                text: pending.text.clone(),
            })
        } else {
            self.finish_hold(live, held)
        }
    }

    /// Where a Stop or Toggle press ends the capture `held` started, if one waits to be taken from
    /// before that capture's own release.
    pub(super) fn ending_press(&self, held: &Started) -> Option<Order> {
        let mut ahead = self.key.clone();
        std::iter::from_fn(|| ahead.take())
            .find(|press| matches!(press.mode, KeyMode::Stop | KeyMode::Toggle))
            .map(|press| press.at)
            .filter(|at| !held.end.precedes(*at))
    }

    /// A key changed during a capture: a Hold key's release ends its capture, a Stop or Toggle
    /// press ends the capture running, and any other press is refused.
    pub(super) async fn on_key(
        &mut self,
        live: &mut Live<R::Session>,
        held: Option<&Started>,
        frames: &mut impl FrameSource,
    ) -> Option<Done> {
        let Some(held) = held else {
            let pressed = self.key_presses();
            if pressed > 0 {
                self.ignore(Refusal::Capturing, pressed, None);
            }
            return None;
        };
        if held.holds()
            && self.key.is_over(held.press)
            && matches!(live.release, Release::Down)
            && self.ending_press(held).is_none()
        {
            return self.on_release(live, held, None, frames).await;
        }
        // Nothing was said in the released hold, so the key held again starts the next one.
        if held.route != CaptureRoute::Control
            && live.released().is_some()
            && !live.heard.spoke
            && !live.heard.words_came
            && !has_words(&live.text.text())
            && self.key.hold_waits()
        {
            self.hold_end = Some("empty");
            return Some(Done::Failed(CaptureError::NothingHeard));
        }
        while let Some(press) = self.key.take() {
            match press.mode {
                KeyMode::Stop | KeyMode::Toggle if matches!(live.release, Release::Down) => {
                    return self.on_release(live, held, Some(&press), frames).await;
                }
                _ => {
                    self.ignore(Refusal::Capturing, 1, Some(press.mode));
                    if press.mode == KeyMode::Start && matches!(live.release, Release::Down) {
                        live.notice = Some(Refusal::Capturing.notice().to_owned());
                        self.publish(live);
                    }
                }
            }
        }
        None
    }

    /// Ends a key capture at its own Hold release or at a Stop or Toggle press.
    /// The recognizer flushes the audio it heard before the ending and delivers the started action.
    async fn on_release(
        &mut self,
        live: &mut Live<R::Session>,
        held: &Started,
        press: Option<&Press>,
        frames: &mut impl FrameSource,
    ) -> Option<Done> {
        let elapsed = held.at.elapsed();
        self.held_for = Some(elapsed);
        let cutoff = if let Some(press) = press {
            self.hold_end = Some(if press.mode == KeyMode::Toggle {
                "toggled"
            } else {
                "stopped"
            });
            Some(Cutoff::at(press.at))
        } else {
            if held.route != CaptureRoute::Control && elapsed < MIN_HOLD {
                self.hold_end = Some("too_short");
                return Some(Done::Failed(CaptureError::HoldTooShort));
            }
            None
        };
        if let Some(cutoff) = cutoff {
            live.cutoff = Some(cutoff);
        }
        let mut queued = Vec::new();
        let cutoff = live.cutoff.as_ref().unwrap_or(&held.end);
        let failure = take_queued_before(frames, cutoff, &mut queued)
            .err()
            .or_else(|| frames.failure());
        if let Some(error) = failure {
            return Some(if interrupts_capture(&error) {
                self.interrupt(frames, live, error, queued, None).await
            } else {
                Done::Failed(error.into())
            });
        }
        for frame in &queued {
            if let Err(stop) = self.on_frame(frames, live, frame).await {
                return Some(Done::from(stop));
            }
        }
        if let Some(error) = frames.failure().filter(interrupts_capture) {
            return Some(self.interrupt(frames, live, error, Vec::new(), None).await);
        }
        if Self::gate_failed(live) {
            return Some(self.no_voice());
        }
        if let Err(stop) = self.end_input(live).await {
            return Some(stop.into());
        }
        self.streaming_hold_released(live);
        None
    }

    pub(super) fn streaming_hold_released(&self, live: &Live<R::Session>) {
        if !live.session.buffers_audio() && live.text.pending().is_none() {
            (self.status)(Feedback::StreamingHoldReleased);
        }
    }

    /// Ends a released hold: what was said, with the words still being recognized, is pasted.
    pub(super) fn finish_hold(
        &mut self,
        live: &mut Live<R::Session>,
        held: Option<&Started>,
    ) -> Done {
        if Self::gate_failed(live) {
            return self.no_voice();
        }
        if let Some(done) = self.keep_released_partial(live) {
            return done;
        }
        let text = live.text.text();
        if !has_words(&text) {
            self.hold_end = Some("empty");
            return Done::Failed(CaptureError::NothingHeard);
        }
        self.hold_end.get_or_insert("released");
        Done::Accepted(CaptureRequest {
            route: held.map_or(CaptureRoute::Paste, |held| held.route),
            text,
        })
    }

    pub(super) fn keep_released_partial(&mut self, live: &mut Live<R::Session>) -> Option<Done> {
        let partial = live.partial.take().filter(|text| has_words(text))?;
        self.on_final(live, &partial)
    }

    /// Records a recognizer that caught up after the release, and how long that took.
    pub(super) fn release_caught_up(&self, live: &Live<R::Session>, released: Instant) {
        self.recorder.metric(
            Event::ReleaseWait,
            "caught_up",
            Some(released.elapsed()),
            json!({"dictation": live.dictation.to_string()}),
        );
    }

    /// Records a hold that stopped waiting for a recognizer still behind at [`FINISH_LIMIT`], and
    /// says the end may be missing when there is text to paste.
    pub(super) fn release_waited(
        &mut self,
        live: &Live<R::Session>,
        released: Instant,
        done: &Done,
    ) {
        let delivered = matches!(done, Done::Accepted(_));
        self.recorder.metric(
            Event::ReleaseWait,
            if delivered { "bound" } else { "empty" },
            Some(released.elapsed()),
            json!({"dictation": live.dictation.to_string()}),
        );
        if delivered {
            self.release_note = Some(RELEASE_BOUND_NOTE.to_owned());
        }
    }

    /// Refuses the presses made during a capture that ended with `outcome`, except a key held again
    /// after a capture that heard nothing: the next [`listen`](Self::listen) starts that one.
    pub(super) fn settle_presses(&mut self, route: Option<CaptureRoute>, outcome: &CaptureOutcome) {
        let restarts = route != Some(CaptureRoute::Control) && outcome.heard_nothing();
        if !(restarts && self.key.hold_waits()) {
            self.refuse_presses();
        }
        if restarts {
            self.listening = ListenState::Active;
        }
    }

    /// Refuses every press no one has taken, as made during the capture.
    pub(super) fn refuse_presses(&mut self) {
        let pressed = self.key_presses();
        if pressed > 0 {
            self.ignore(Refusal::Capturing, pressed, None);
        }
    }

    /// Every press no one has taken, as refusals.
    pub(super) fn key_presses(&mut self) -> u64 {
        let mut presses = 0;
        while self.key.take().is_some() {
            presses += 1;
        }
        presses + self.key.take_lost()
    }

    /// Says that `count` presses of the dictation key started nothing, and why.
    pub(super) fn refuse_key(&self, refusal: Refusal, count: u64, mode: Option<KeyMode>) {
        refusal.record(&self.recorder, count, mode);
        (self.status)(Feedback::KeyRefused(refusal));
        (self.notice)(refusal.notice());
    }

    /// Refuses `count` presses during the capture, keeping the refusal to be told with it.
    pub(super) fn ignore(&mut self, refusal: Refusal, count: u64, mode: Option<KeyMode>) {
        self.refuse_key(refusal, count, mode);
        self.ignored.push(refusal);
    }
}
