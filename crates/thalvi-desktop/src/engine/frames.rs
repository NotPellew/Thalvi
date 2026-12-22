//! Judging each microphone frame and feeding the recognizer.

use serde_json::json;
use tokio::time::Instant;

use super::live::{Done, Live, Release, Stop, idle_error};
use super::{
    CONTINUATION_FRAMES, CaptureError, CuePlayer, Engine, FrameSource, LEADING_SILENCE_FRAMES,
    RELEASE_SILENCE, VOICE_FRAMES, WakeDetector, loudness,
};
use crate::capture::{CaptureRoute, EndingSource, Promotion, QuietStep};
use crate::frame::{FRAME_TIME, Frame, Queued};
use crate::metrics::Event;
use crate::recognizer::{Recognizer, RecognizerSession};

impl<R, W, C> Engine<R, W, C>
where
    R: Recognizer + 'static,
    R::Session: 'static,
    W: WakeDetector,
    C: CuePlayer + 'static,
{
    /// Judges one frame and sends it, or holds it while an ending is pending and the user has
    /// not been heard continuing.
    pub(super) async fn on_frame(
        &mut self,
        frames: &mut impl FrameSource,
        live: &mut Live<R::Session>,
        queued: &Queued,
    ) -> Result<Option<Done>, Stop> {
        let now = Instant::now();
        live.last_audio = now;
        let frame = &queued.frame;
        self.level.send_replace(loudness(frame));
        // Frames queued before the release are still the hold's, however late they are read. Once
        // the key is up nothing queued after it is said to the recognizer: what is still being
        // recognized finishes, and an aside spoken after the release stays out of the text.
        if live.after_release(queued.order) {
            return Ok(None);
        }
        let pending = live.text.pending().is_some();
        // A partial-armed ending keeps audio flowing so the recognizer can still send its final.
        let holding = live
            .text
            .pending()
            .is_some_and(|ending| ending.source == EndingSource::Final);
        live.speech = self.vad.speech(frame, pending);
        if matches!(live.release, Release::Answered) {
            if live.speech {
                self.pause_for_speech(live);
                return Ok(None);
            }
            if frames.failure().is_some() {
                return Ok(None);
            }
            return Ok(self.on_quiet_frame(live, now));
        }
        if live.speech {
            live.heard.last = Some(now);
            live.heard.spoke = true;
            if !live.heard.words_came {
                live.heard.first.get_or_insert(now);
            }
        }
        if live.session.buffers_audio() && live.voiced < VOICE_FRAMES {
            let voice = self.buffer_voice(live, frame, now).await?;
            if !voice
                && matches!(live.release, Release::Over)
                && now.duration_since(live.voice_at.unwrap_or(live.started))
                    >= self.pauses.get(CaptureRoute::Paste)
                && frames.failure().is_none()
            {
                self.recorder
                    .metric(Event::RecognitionSkipped, "silence", None, json!({}));
                self.hold_end = Some("empty");
                return Err(Stop::Failed(CaptureError::NothingHeard));
            }
            return Ok(None);
        }
        if !holding {
            live.speech_run = 0;
            live.relayed = false;
            let mut out: Vec<Frame> = live.held.drain(..).collect();
            out.push(*frame);
            self.send(live, &out).await?;
            if frames.failure().is_some() {
                return Ok(None);
            }
            if live.speech {
                self.pause_for_speech(live);
            } else if let Some(done) = self.on_quiet_frame(live, now) {
                return Ok(Some(done));
            }
            if live.session.buffers_audio()
                && matches!(live.release, Release::Over)
                && !live.speech
                && live.heard.last.is_some_and(|last| {
                    now.duration_since(last) >= self.pauses.get(CaptureRoute::Paste)
                })
            {
                self.end_input(live).await?;
            }
            return Ok(None);
        }
        self.hold_frame(frames, live, frame, now).await
    }

    /// Buffers a whole clip until there is enough voice to transcribe it.
    pub(super) async fn buffer_voice(
        &mut self,
        live: &mut Live<R::Session>,
        frame: &Frame,
        now: Instant,
    ) -> Result<bool, Stop> {
        let voice = self.gate_vad.speech(frame, false);
        if voice {
            live.voiced += 1;
            live.voice_at = Some(now);
        } else if live.voiced == 0 && live.unsent.len() == LEADING_SILENCE_FRAMES {
            live.unsent.remove(0);
        }
        live.unsent.push(*frame);
        if live.voiced == VOICE_FRAMES {
            let out = std::mem::take(&mut live.unsent);
            self.send(live, &out).await?;
        }
        Ok(voice)
    }

    /// Holds a frame while a final-armed ending waits for the user to be heard continuing.
    async fn hold_frame(
        &mut self,
        frames: &mut impl FrameSource,
        live: &mut Live<R::Session>,
        frame: &Frame,
        now: Instant,
    ) -> Result<Option<Done>, Stop> {
        if live.held.len() == usize::from(CONTINUATION_FRAMES) {
            live.held.pop_front();
        }
        live.held.push_back(*frame);
        live.speech_run = if live.speech {
            live.speech_run.saturating_add(1)
        } else {
            0
        };
        if !live.speech
            && frames.failure().is_none()
            && let Some(done) = self.on_quiet_frame(live, now)
        {
            return Ok(Some(done));
        }
        // Words the recognizer still owes need the audio after them to come out.
        if live.relayed || live.owes_words(self.pauses) {
            self.pause_for_speech(live);
            let out: Vec<Frame> = live.held.drain(..).collect();
            return self.send(live, &out).await.map(|()| None);
        }
        if live.speech_run >= CONTINUATION_FRAMES {
            live.relayed = true;
            self.ending_state("local_speech_relayed");
            self.pause_for_speech(live);
            let out: Vec<Frame> = live.held.drain(..).collect();
            return self.send(live, &out).await.map(|()| None);
        }
        Ok(None)
    }

    /// Counts one quiet frame: it starts a countdown, or arms the ending a partial heard.
    fn on_quiet_frame(&mut self, live: &mut Live<R::Session>, now: Instant) -> Option<Done> {
        let promotion = match live.text.on_quiet_frame(now) {
            QuietStep::Nothing => return None,
            QuietStep::CountdownStarted => {
                self.ending_state("quiet_started");
                self.publish(live);
                return None;
            }
            QuietStep::Promoted(promotion) => promotion,
        };
        if let Some(partial) = &live.partial {
            self.recorder
                .text(&live.dictation, format!("heard: {partial}"));
        }
        match promotion {
            Promotion::NeverMind { dictated } => Some(Done::NeverMind(dictated)),
            Promotion::Armed(pending) => {
                let done = self.on_armed(live, pending);
                self.publish(live);
                done
            }
        }
    }

    /// Stops a running countdown while the user is heard speaking, before any words come back.
    fn pause_for_speech(&self, live: &mut Live<R::Session>) {
        if live.speech && live.text.on_local_speech() {
            self.ending_state("local_speech_paused");
            self.publish(live);
        }
    }

    /// Sends `frames` and keeps them as what the user said; once the input has ended, sends none.
    pub(super) async fn send(
        &mut self,
        live: &mut Live<R::Session>,
        frames: &[Frame],
    ) -> Result<(), Stop> {
        if live.released().is_some() {
            return Ok(());
        }
        self.feed(live, frames).await?;
        if live.speech {
            live.sent_speech = Some(live.sent_audio);
        }
        if live.keep_sent {
            live.sent.extend_from_slice(frames);
        }
        Ok(())
    }

    /// Sends `frames` to the recognizer, giving up when the user cancels or a capture limit
    /// passes while the recognizer is not taking audio.
    async fn feed(&mut self, live: &mut Live<R::Session>, frames: &[Frame]) -> Result<(), Stop> {
        let limits = self.limits;
        for frame in frames {
            tokio::select! {
                biased;
                _ = self.cancel.changed() => return Err(Stop::Cancelled),
                sent = live.session.send_frame(frame) => {
                    sent.map_err(|e| Stop::Failed(e.into()))?;
                    live.sent_audio += FRAME_TIME;
                }
                () = tokio::time::sleep_until(live.last_words + limits.idle()) => {
                    return Err(Stop::Failed(idle_error(
                        limits.idle(),
                        &live.text,
                        self.ending_listener,
                        live.is_hold(),
                    )));
                }
                () = tokio::time::sleep_until(live.started + limits.max()) => {
                    return Err(Stop::Failed(CaptureError::TooLong(limits.max())));
                }
            }
        }
        Ok(())
    }

    /// Ends the input once, and starts the recognizer's release timer.
    pub(super) async fn end_input(&mut self, live: &mut Live<R::Session>) -> Result<(), Stop> {
        live.session.hold_released();
        if live.session.buffers_audio() {
            tokio::select! {
                biased;
                _ = self.cancel.changed() => return Err(Stop::Cancelled),
                result = live.session.finish_audio() => result.map_err(|error| Stop::Failed(error.into()))?,
            }
        } else {
            if live.session.needs_release_silence() {
                self.feed(live, &RELEASE_SILENCE).await?;
            }
            live.session.input_ended();
        }
        live.release = Release::Tail(Instant::now());
        self.publish(live);
        Ok(())
    }
}
