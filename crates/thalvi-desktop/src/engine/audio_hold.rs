//! A push-to-talk recording, bounded by the key events and independent of speech recognition.

use serde_json::json;
use tokio::time::Instant;

use super::release::take_queued_before;
use super::{
    CaptureError, CuePlayer, Engine, EngineState, FrameSource, MIC_TIMEOUT, MIN_HOLD, WakeDetector,
    loudness,
};
use crate::frame::{Order, Queued};
use crate::hold::{Cutoff, Press, Refusal};
use crate::metrics::Event;
use crate::recognizer::Recognizer;

/// A unique key-down and the release belonging to it.
#[derive(Debug)]
pub struct AudioHold {
    number: u64,
    start: Order,
    release: Cutoff,
}

impl PartialEq for AudioHold {
    fn eq(&self, other: &Self) -> bool {
        self.start == other.start
    }
}

impl Eq for AudioHold {}

impl AudioHold {
    pub(super) fn new(press: Press) -> Self {
        Self {
            number: press.number,
            start: press.since.unwrap_or(press.at),
            release: press.release,
        }
    }

    fn includes(&self, queued: &Queued) -> bool {
        queued.order >= self.start && !self.release.precedes(queued.order)
    }
}

/// Mono PCM from a finished audio hold.
pub struct AudioClip(Vec<i16>);

impl AudioClip {
    #[must_use]
    pub fn samples(&self) -> &[i16] {
        &self.0
    }
}

impl<R, W, C> Engine<R, W, C>
where
    R: Recognizer + 'static,
    R::Session: 'static,
    W: WakeDetector,
    C: CuePlayer + 'static,
{
    /// Records only frames published during this hold. Cancellation discards them.
    ///
    /// # Errors
    /// The microphone failed or the hold was too short or too long.
    pub async fn record_audio(
        &mut self,
        frames: &mut impl FrameSource,
        hold: AudioHold,
    ) -> Result<Option<AudioClip>, CaptureError> {
        self.cancel.borrow_and_update();
        self.set_state(&EngineState::Capturing {
            committed: String::new(),
            partial: None,
            notice: Some("Recording audio · Release to copy".to_owned()),
        });
        let started = Instant::now();
        self.recorder.metric(
            Event::HoldStart,
            "ok",
            None,
            json!({"action":"audio","mode":"hold"}),
        );
        let result = self.collect_audio(frames, &hold, started).await;
        self.level.send_replace(0.0);
        self.set_state(&EngineState::Listening);
        let outcome = match &result {
            Ok(Some(_)) => "released",
            Ok(None) => "cancelled",
            Err(error) => error.kind(),
        };
        self.recorder.metric(
            Event::HoldEnd,
            outcome,
            Some(started.elapsed()),
            json!({"action":"audio","mode":"hold"}),
        );
        result
    }

    async fn collect_audio(
        &mut self,
        frames: &mut impl FrameSource,
        hold: &AudioHold,
        started: Instant,
    ) -> Result<Option<AudioClip>, CaptureError> {
        let mut pcm = Vec::new();
        for queued in self.wake_clip.iter().filter(|q| hold.includes(q)) {
            pcm.extend_from_slice(&queued.frame);
        }
        let limit = self.limits.max();
        let mut last_frame = started;
        loop {
            tokio::select! {
                biased;
                _ = self.cancel.changed() => return Ok(None),
                () = tokio::time::sleep_until(started + limit) => return Err(CaptureError::TooLong(limit)),
                () = tokio::time::sleep_until(last_frame + MIC_TIMEOUT) => return Err(CaptureError::MicStopped),
                changed = self.key.changed() => {
                    if changed.is_err() {
                        return Ok(None);
                    }
                    let count = self.key_presses();
                    if count > 0 {
                        self.refuse_key(Refusal::Capturing, count, None);
                    }
                    if self.key.is_over(hold.number) {
                        break;
                    }
                }
                next = frames.next() => {
                    let queued = next?;
                    last_frame = Instant::now();
                    if hold.includes(&queued) {
                        self.level.send_replace(loudness(&queued.frame));
                        pcm.extend_from_slice(&queued.frame);
                    }
                }
            }
        }
        let mut tail = Vec::new();
        take_queued_before(frames, &hold.release, &mut tail)?;
        if let Some(error) = frames.failure() {
            return Err(error.into());
        }
        for queued in tail.iter().filter(|q| hold.includes(q)) {
            pcm.extend_from_slice(&queued.frame);
        }
        if started.elapsed() < MIN_HOLD || pcm.is_empty() {
            return Err(CaptureError::HoldTooShort);
        }
        Ok(Some(AudioClip(pcm)))
    }
}
