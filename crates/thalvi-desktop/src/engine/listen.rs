//! Waits for a wake word or a dictation key and prepares the capture they start.

use serde_json::{Value, json};
use tokio::time::Instant;

use super::live::{Started, Woke};
use super::{
    ACTIVITY_PEAK, CuePlayer, Engine, EngineState, FrameSource, HOLD_PREROLL_FRAMES, LEVEL_SPAN,
    LEVEL_WINDOW, ListenError, ListenState, WAKE_CLIP_FRAMES, WAKE_FLOOR_FRAMES, WAKE_FLOOR_PEAK,
    WakeDetector, WakeTrigger, loudness, millis,
};
use crate::frame::{FRAME_SAMPLES, Frame, Queued};
use crate::hold::{Action, KeyMode, Press, Refusal};
use crate::metrics::{Dictation, Event};
use crate::recognizer::Recognizer;
use crate::wake::{WakeEvent, WakeFrame};
use crate::wake_stats::{Latency, LatencySummary, NearMisses};

/// A score to three decimals.
fn round3(score: f32) -> f64 {
    (f64::from(score) * 1000.0).round() / 1000.0
}

/// The dictation head's score for one frame, to three decimals.
fn scores(wake: &WakeFrame) -> Value {
    json!({"capture": round3(wake.capture)})
}

impl<R, W, C> Engine<R, W, C>
where
    R: Recognizer + 'static,
    R::Session: 'static,
    W: WakeDetector,
    C: CuePlayer + 'static,
{
    /// Scores microphone frames until a wake word is heard or the dictation key goes down. A key
    /// already down when listening starts counts for nothing until it is released and pressed again.
    /// Dropping this future preserves pending presses until listening resumes or `stop_listening`.
    ///
    /// On [`WakeTrigger::Capture`] the microphone gate is already off, so nothing said before
    /// the wake cue reaches the capture; call [`capture`](Self::capture) next.
    ///
    /// # Errors
    /// Fails when the microphone or the wake models stop working.
    pub async fn listen(
        &mut self,
        frames: &mut impl FrameSource,
    ) -> Result<WakeTrigger, ListenError> {
        self.set_state(&EngineState::Listening);
        if self.listening == ListenState::Stopped {
            self.key.skip();
        }
        self.listening = ListenState::Active;
        // A capture the caller abandoned before it began leaves its start behind; the next one is
        // not that hold or that wake.
        self.held = None;
        self.woke = None;
        let reset = std::time::Instant::now();
        self.wake.reset();
        self.wake_clip.clear();
        self.refused = false;
        self.recorder
            .metric(Event::WakeReset, "ok", Some(reset.elapsed()), Value::Null);
        let mut misses = NearMisses::new(self.capture_threshold);
        let mut latency = Latency::default();
        let heard = self.scan(frames, &mut misses, &mut latency).await;
        if matches!(
            heard,
            Ok(WakeTrigger::Capture | WakeTrigger::Key | WakeTrigger::Audio(_))
        ) {
            self.finish_ending_cues(matches!(
                heard,
                Ok(WakeTrigger::Key | WakeTrigger::Audio(_))
            ))
            .await;
        }
        self.listening = ListenState::Stopped;
        if let Some(summary) = latency.finish() {
            self.latency_line(summary);
        }
        heard
    }

    pub(super) async fn finish_ending_cues(&mut self, open_mic: bool) {
        if self.ending_cues.is_empty() {
            return;
        }
        self.cancel_tx
            .send_modify(|count| *count = count.wrapping_add(1));
        while self.ending_cues.join_next().await.is_some() {}
        if open_mic && !self.gate.is_enabled() {
            self.gate.set_enabled(true);
        }
    }

    async fn scan(
        &mut self,
        frames: &mut impl FrameSource,
        misses: &mut NearMisses,
        latency: &mut Latency,
    ) -> Result<WakeTrigger, ListenError> {
        let metrics = self.recorder.kinds().metrics;
        let mut key_open = true;
        loop {
            // The biased key branch is polled first; spending budget lets frames and timers run even if it stays ready.
            tokio::task::consume_budget().await;
            let frame = tokio::select! {
                biased;
                changed = self.key.changed(), if key_open => {
                    key_open = changed.is_ok();
                    let press = self.key.take();
                    self.ignore_lost();
                    match press {
                        Some(press) if press.mode == KeyMode::Stop => {
                            self.refuse_key(Refusal::NothingToStop, 1, Some(press.mode));
                        }
                        Some(press) => {
                            return Ok(self.begin_capture(press));
                        }
                        None => {}
                    }
                    continue;
                }
                frame = frames.next() => frame,
            };
            let queued = match frame {
                Ok(queued) => queued,
                Err(error) => {
                    self.level.send_replace(0.0);
                    return Err(error.into());
                }
            };
            let frame = queued.frame;
            self.level.send_replace(loudness(&frame));
            self.note_level(&frame, latency);
            self.remember(&queued);
            // Only the hold keys start a capture: the wake model has nothing to score for.
            if !self.wake_words {
                continue;
            }
            let wake = match self.wake.process(&frame) {
                Ok(wake) => wake,
                Err(error) => {
                    self.recorder
                        .metric(Event::WakeInference, "error", None, Value::Null);
                    self.level.send_replace(0.0);
                    return Err(error.into());
                }
            };
            if metrics {
                if let Some(peak) = misses.observe(wake.capture) {
                    self.recorder.metric(
                        Event::WakeNearMiss,
                        "capture",
                        None,
                        json!({"peak": round3(peak), "threshold": round3(self.capture_threshold)}),
                    );
                }
                if let Some(summary) = latency.record(Instant::now(), wake.inference) {
                    self.latency_line(summary);
                }
            }
            if self.refuse_quiet(&wake) {
                continue;
            }
            match wake.event {
                Some(WakeEvent::Capture) => {
                    let dictation = self.recorder.begin();
                    self.clip_wake(&dictation);
                    self.woke = Some(Woke {
                        at: Instant::now(),
                        dictation,
                    });
                    self.gate.set_enabled(false);
                    self.level.send_replace(0.0);
                    return Ok(WakeTrigger::Capture);
                }
                None => {}
            }
        }
    }

    /// Starts the capture, leaving the microphone open: the user talks from the press on. A
    /// paste-last press starts none and is handed on with its release.
    pub(super) fn begin_capture(&mut self, press: Press) -> WakeTrigger {
        let route = match press.action {
            Action::Audio => {
                return WakeTrigger::Audio(super::AudioHold::new(press));
            }
            Action::PasteLast => return WakeTrigger::PasteLast(press.release),
            Action::Dictate => crate::capture::CaptureRoute::Paste,
            Action::Write => crate::capture::CaptureRoute::Write,
        };
        let at = Instant::now();
        let heard = if let Some(since) = press.since {
            self.wake_clip
                .iter()
                .filter(|queued| queued.order >= since)
                .copied()
                .collect()
        } else {
            let skip = self.wake_clip.len().saturating_sub(HOLD_PREROLL_FRAMES);
            self.wake_clip.iter().skip(skip).copied().collect()
        };
        self.held = Some(Started {
            press: press.number,
            since: None,
            route,
            mode: press.mode,
            at,
            end: press.release,
            heard,
        });
        self.woke = Some(Woke {
            at,
            dictation: self.recorder.begin(),
        });
        self.level.send_replace(0.0);
        WakeTrigger::Key
    }

    fn latency_line(&self, summary: LatencySummary) {
        self.recorder.metric(
            Event::WakeInference,
            "summary",
            None,
            json!({
                "count": summary.count,
                "p50_ms": millis(summary.p50),
                "p95_ms": millis(summary.p95),
                "max_ms": millis(summary.max),
                "sound_ms": millis(summary.sound),
                "quiet_ms": millis(summary.quiet),
                "switches": summary.switches,
            }),
        );
    }

    /// Keeps `frame` for the wake level check and, when audio is recorded, the wake clip.
    fn remember(&mut self, queued: &Queued) {
        if self.wake_clip.len() == WAKE_CLIP_FRAMES {
            self.wake_clip.pop_front();
        }
        self.wake_clip.push_back(*queued);
    }

    /// Whether `wake` is too quiet to be speech and is dropped, recording the first frame of each
    /// run of refused wakes.
    fn refuse_quiet(&mut self, wake: &WakeFrame) -> bool {
        let level = self.wake_peak();
        if wake.event.is_none() || level >= WAKE_FLOOR_PEAK {
            self.refused = false;
            return false;
        }
        if !self.refused {
            self.refused = true;
            let mut fields = scores(wake);
            fields["level"] = json!(level);
            fields["floor"] = json!(WAKE_FLOOR_PEAK);
            self.recorder
                .metric(Event::WakeRefused, "capture", None, fields);
        }
        true
    }

    /// The largest sample magnitude over the last [`WAKE_FLOOR_FRAMES`] frames.
    fn wake_peak(&self) -> u16 {
        let recent = self.wake_clip.iter().rev().take(WAKE_FLOOR_FRAMES);
        recent
            .flat_map(|queued| queued.frame.iter().map(|sample| sample.unsigned_abs()))
            .max()
            .unwrap_or(0)
    }

    /// Records the frames up to and including the wake frame, oldest first.
    fn clip_wake(&self, dictation: &Dictation) {
        if !self.recorder.kinds().audio {
            return;
        }
        let mut pcm = Vec::with_capacity(self.wake_clip.len() * FRAME_SAMPLES);
        for queued in &self.wake_clip {
            pcm.extend_from_slice(&queued.frame);
        }
        self.recorder.wake_audio(dictation, pcm);
    }

    fn note_level(&mut self, frame: &Frame, latency: &mut Latency) {
        if !self.recorder.kinds().metrics {
            return;
        }
        self.level_frames += 1;
        self.level_activity |= frame.iter().any(|s| s.unsigned_abs() >= ACTIVITY_PEAK);
        if self.level_frames == LEVEL_WINDOW {
            latency.level(self.level_activity, LEVEL_SPAN);
            self.level_frames = 0;
            self.level_activity = false;
        }
    }

    /// Says so at once for presses that were over before the key was looked at.
    pub(super) fn ignore_lost(&mut self) {
        let lost = self.key.take_lost();
        if lost > 0 {
            self.refuse_key(Refusal::TooQuick, lost, None);
        }
    }
}
