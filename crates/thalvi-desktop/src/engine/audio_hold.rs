//! A push-to-talk recording with a disposable on-device preview.

use serde_json::json;
use tokio::time::Instant;

use super::release::take_queued_before;
use super::{
    CaptureError, CuePlayer, Engine, EngineState, FrameSource, MIC_TIMEOUT, MIN_HOLD, WakeDetector,
    loudness,
};
use crate::frame::{Order, Queued};
use crate::hold::{Action, Cutoff, Press, Refusal};
use crate::local::AudioPreview;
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
#[derive(Debug)]
pub struct AudioClip(Vec<i16>);

impl AudioClip {
    #[must_use]
    pub fn samples(&self) -> &[i16] {
        &self.0
    }
}

/// What a finished audio hold hands back.
#[derive(Debug)]
pub enum AudioHoldOutcome {
    /// The key was released; the clip holds the hold's audio.
    Released(AudioClip),
    /// The user cancelled; the audio is discarded.
    Cancelled,
    /// The hold stopped before release; `clip` holds what was recorded, if any.
    Stopped {
        clip: Option<AudioClip>,
        error: CaptureError,
    },
}

impl<R, W, C> Engine<R, W, C>
where
    R: Recognizer + 'static,
    R::Session: 'static,
    W: WakeDetector,
    C: CuePlayer + 'static,
{
    /// Records only frames published during this hold. Cancellation discards them.
    pub async fn record_audio(
        &mut self,
        frames: &mut impl FrameSource,
        hold: AudioHold,
        show_preview: bool,
    ) -> AudioHoldOutcome {
        self.cancel.borrow_and_update();
        let started = Instant::now();
        let preview = if show_preview {
            self.recognizer.audio_preview()
        } else {
            None
        };
        self.set_state(&EngineState::RecordingAudio {
            preview: preview.as_ref().map(|_| String::new()),
        });
        self.recorder.metric(
            Event::HoldStart,
            "ok",
            None,
            json!({"action":Action::Audio.name(),"mode":"hold"}),
        );
        let result = self.collect_audio(frames, &hold, started, preview).await;
        self.level.send_replace(0.0);
        self.set_state(&EngineState::Listening);
        let outcome = match &result {
            AudioHoldOutcome::Released(_) => "released",
            AudioHoldOutcome::Cancelled => "cancelled",
            AudioHoldOutcome::Stopped { error, .. } => error.kind(),
        };
        self.recorder.metric(
            Event::HoldEnd,
            outcome,
            Some(started.elapsed()),
            json!({"action":Action::Audio.name(),"mode":"hold"}),
        );
        result
    }

    fn append_audio(
        &self,
        pcm: &mut Vec<i16>,
        preview: &mut Option<AudioPreview>,
        queued: &Queued,
    ) {
        pcm.extend_from_slice(&queued.frame);
        if preview
            .as_ref()
            .is_some_and(|stream| stream.push(&queued.frame).is_err())
        {
            *preview = None;
            self.set_state(&EngineState::RecordingAudio { preview: None });
        }
    }

    async fn collect_audio(
        &mut self,
        frames: &mut impl FrameSource,
        hold: &AudioHold,
        started: Instant,
        mut preview: Option<AudioPreview>,
    ) -> AudioHoldOutcome {
        let mut pcm = Vec::new();
        for queued in self.wake_clip.iter().filter(|q| hold.includes(q)) {
            self.append_audio(&mut pcm, &mut preview, queued);
        }
        let limit = self.limits.max();
        let mut last_frame = started;
        let mut stopped: Option<CaptureError> = None;
        loop {
            tokio::select! {
                biased;
                _ = self.cancel.changed() => return AudioHoldOutcome::Cancelled,
                () = tokio::time::sleep_until(started + limit) => {
                    stopped = Some(CaptureError::TooLong(limit));
                    break;
                }
                () = tokio::time::sleep_until(last_frame + MIC_TIMEOUT) => {
                    stopped = Some(CaptureError::MicStopped);
                    break;
                }
                changed = self.key.changed() => {
                    if changed.is_err() {
                        return AudioHoldOutcome::Cancelled;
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
                    let queued = match next {
                        Ok(queued) => queued,
                        Err(error) => {
                            stopped = Some(CaptureError::Audio(error));
                            break;
                        }
                    };
                    last_frame = Instant::now();
                    if hold.includes(&queued) {
                        self.level.send_replace(loudness(&queued.frame));
                        self.append_audio(&mut pcm, &mut preview, &queued);
                    }
                }
                words = async {
                    match &mut preview {
                        Some(stream) => stream.next_text().await,
                        None => std::future::pending().await,
                    }
                } => {
                    if words.is_none() {
                        preview = None;
                    }
                    self.set_state(&EngineState::RecordingAudio { preview: words });
                }
            }
        }
        if let Some(error) = stopped {
            let clip = (!pcm.is_empty()).then_some(AudioClip(pcm));
            return AudioHoldOutcome::Stopped { clip, error };
        }
        let mut tail = Vec::new();
        if let Err(error) = take_queued_before(frames, &hold.release, &mut tail) {
            let clip = (!pcm.is_empty()).then_some(AudioClip(pcm));
            return AudioHoldOutcome::Stopped {
                clip,
                error: error.into(),
            };
        }
        if let Some(error) = frames.failure() {
            let clip = (!pcm.is_empty()).then_some(AudioClip(pcm));
            return AudioHoldOutcome::Stopped {
                clip,
                error: error.into(),
            };
        }
        for queued in tail.iter().filter(|q| hold.includes(q)) {
            pcm.extend_from_slice(&queued.frame);
        }
        if started.elapsed() < MIN_HOLD || pcm.is_empty() {
            return AudioHoldOutcome::Stopped {
                clip: None,
                error: CaptureError::HoldTooShort,
            };
        }
        AudioHoldOutcome::Released(AudioClip(pcm))
    }
}
