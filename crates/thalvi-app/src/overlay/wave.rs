//! Microphone loudness shaping, smoothing, continuous trail history and strand amplitude.

use std::time::Duration;

use thalvi_desktop::theme::overlay::WAVE_H;

pub(super) const HISTORY: usize = 40;
const SAMPLE_S: f64 = 0.08;
pub(super) const TRAIL: usize = 32;
const TRAIL_S: f32 = 0.05;
const QUIET_FLOOR: f32 = 0.06;
const SPEECH_CURVE: f32 = 0.85;
const LIVE_ATTACK: f32 = 0.58;
const LIVE_RELEASE: f32 = 0.28;
const LIVE_REST: f32 = 0.003;
pub(super) const FRAME: Duration = Duration::from_millis(16);
pub(super) const SETTLED_FRAME: Duration = Duration::from_millis(100);
pub(super) const SETTLED_BELOW: f32 = 0.015;

fn fraction(delta: f64, period: f64) -> f32 {
    Duration::from_secs_f64((delta / period).clamp(0.0, 1.0)).as_secs_f32()
}

/// Maps logarithmic mic loudness (`-60..=-10 dBFS`) into calm silence and expressive speech height.
pub(super) fn speech_energy(level: f32) -> f32 {
    let active = ((level - QUIET_FLOOR) / (1.0 - QUIET_FLOOR)).clamp(0.0, 1.0);
    active.powf(SPEECH_CURVE)
}

/// The mic wave's recent loudness and motion, stepped by the overlay's poll.
#[derive(Clone, Debug)]
pub(super) struct Wave {
    pub(super) history: [f32; HISTORY],
    pub(super) smoothed: f32,
    pub(super) phase: f32,
    pub(super) last_frame: Option<f64>,
    pub(super) last_sample: Option<f64>,
    pub(super) sample_age: f32,
    pub(super) live: f32,
    pub(super) trail: [f32; TRAIL],
    pub(super) last_trail: Option<f64>,
    pub(super) trail_age: f32,
    pub(super) settled: bool,
}

impl Default for Wave {
    fn default() -> Self {
        Self {
            history: [0.0; HISTORY],
            smoothed: 0.0,
            phase: 0.0,
            last_frame: None,
            last_sample: None,
            sample_age: 0.0,
            live: 0.0,
            trail: [0.0; TRAIL],
            last_trail: None,
            trail_age: 0.0,
            settled: false,
        }
    }
}

impl Wave {
    fn is_settled(&self, level: f32) -> bool {
        self.smoothed < SETTLED_BELOW
            && self.live < SETTLED_BELOW
            && level < SETTLED_BELOW
            && self.history.iter().all(|sample| *sample < SETTLED_BELOW)
            && self.trail.iter().all(|sample| *sample < SETTLED_BELOW)
    }

    /// Advances to `now` (seconds); the time to wait for the next frame.
    pub(super) fn step(&mut self, now: f64, level: f32) -> Duration {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "frame delta is bounded by the idle frame interval"
        )]
        let drift = self.last_frame.map_or(0.0, |last| {
            (now - last).clamp(0.0, SETTLED_FRAME.as_secs_f64())
        }) as f32;
        let elapsed = drift.min(0.05);
        self.last_frame = Some(now);
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "floor counts whole intervals; only the first 40 matter, and negative deltas saturate to zero"
        )]
        let due = self
            .last_sample
            .map_or(HISTORY, |last| ((now - last) / SAMPLE_S).floor() as usize);
        if due > 0 {
            let fresh = due.min(HISTORY);
            self.history.rotate_left(fresh);
            for sample in &mut self.history[HISTORY - fresh..] {
                *sample = level;
            }
            self.last_sample = Some(match self.last_sample {
                Some(last) if due <= HISTORY => {
                    #[expect(
                        clippy::cast_precision_loss,
                        reason = "due is at most HISTORY (40) here"
                    )]
                    let advanced = last + due as f64 * SAMPLE_S;
                    advanced
                }
                _ => now,
            });
        }
        self.sample_age = self
            .last_sample
            .map_or(0.0, |last| fraction(now - last, SAMPLE_S));
        let pace = |rate: f32| 1.0 - (1.0 - rate).powf(elapsed * 60.0);
        let rate = if level > self.smoothed { 0.35 } else { 0.08 };
        self.smoothed += (level - self.smoothed) * pace(rate);
        self.phase += 1.1 * drift + elapsed * 3.2 * self.smoothed;
        let energy = speech_energy(level);
        if elapsed > 0.0 {
            let live_rate = if energy > self.live {
                LIVE_ATTACK
            } else {
                LIVE_RELEASE
            };
            self.live += (energy - self.live) * pace(live_rate);
        } else {
            self.live = energy;
        }
        if energy == 0.0 && self.live < LIVE_REST {
            self.live = 0.0;
        }
        let trail_period = f64::from(TRAIL_S);
        match self.last_trail {
            None => {
                self.last_trail = Some(now);
                self.trail_age = 0.0;
            }
            Some(last) => {
                let mut trail_due = 0usize;
                let mut cursor = last;
                while now - cursor >= trail_period && trail_due < TRAIL {
                    cursor += trail_period;
                    trail_due += 1;
                }
                if now - cursor >= trail_period {
                    self.trail.fill(self.live);
                    self.last_trail = Some(now);
                } else if trail_due > 0 {
                    self.trail.rotate_left(trail_due);
                    for sample in &mut self.trail[TRAIL - trail_due..] {
                        *sample = self.live;
                    }
                    self.last_trail = Some(cursor);
                }
                self.trail_age = self
                    .last_trail
                    .map_or(0.0, |last| fraction(now - last, trail_period));
            }
        }
        self.settled = self.is_settled(level);
        if self.settled { SETTLED_FRAME } else { FRAME }
    }

    /// Continuous speech energy (`0..=1`) at `age_s` seconds in the past (`0.0` is live).
    pub(super) fn trail_at(&self, age_s: f32) -> f32 {
        let units = age_s.max(0.0) / TRAIL_S;
        let u = self.trail_age;
        if units <= u && u > 1e-4 {
            let share = units / u;
            return self.live * (1.0 - share) + self.trail[TRAIL - 1] * share;
        }
        let mut shifted = (units - u).max(0.0);
        let mut step = 0usize;
        while shifted >= 1.0 && step < TRAIL {
            shifted -= 1.0;
            step += 1;
        }
        let at = |back: usize| {
            if back < TRAIL {
                self.trail[TRAIL - 1 - back]
            } else {
                0.0
            }
        };
        at(step) * (1.0 - shifted) + at(step + 1) * shifted
    }

    pub(super) fn amplitude(&self, x: f32, seconds: f32) -> f32 {
        let distance = (x - 0.5).abs() * 2.0;
        let travel = distance * 14.0;
        let recent = if travel <= self.sample_age && self.sample_age > 1e-4 {
            let share = travel / self.sample_age;
            self.smoothed * (1.0 - share) + self.history[HISTORY - 1] * share
        } else {
            #[expect(clippy::cast_precision_loss, reason = "HISTORY is 40")]
            let at = (HISTORY - 1) as f32 - (travel - self.sample_age);
            let index = at.floor();
            let share = at - index;
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "index is within 25..39"
            )]
            let index = index as usize;
            let sample = |i: usize| self.history.get(i).copied().unwrap_or(0.0);
            sample(index) * (1.0 - share) + sample(index + 1) * share
        };
        let breathing = 0.035 + 0.012 * (seconds * 2.2).sin();
        let envelope = (-((x - 0.5) / 0.27).powi(2)).exp();
        WAVE_H
            * 0.47
            * envelope
            * (breathing + 0.95 * (self.smoothed * (1.0 - distance * 0.6)).max(recent))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wave_trail_glides_continuously_stays_calm_under_the_quiet_floor_and_decays_to_rest() {
        let mut wave = Wave::default();
        for frame in 0..10 {
            wave.step(f64::from(frame) / 60.0, 0.05);
        }
        assert_eq!(wave.live, 0.0, "room floor stays calm");
        assert_eq!(wave.trail_at(0.0), 0.0);
        assert_eq!(wave.trail_at(0.2), 0.0);

        // Onset lifts promptly on the first speech frames.
        wave.step(10.0 / 60.0, 0.85);
        assert!(wave.live > 0.3, "fast attack on speech: {}", wave.live);
        let mut clock = 10.0 / 60.0;
        let mut max_step_jump = 0.0f32;
        let mut prev_sample = wave.trail_at(0.15);
        for _ in 0..30 {
            clock += 1.0 / 60.0;
            wave.step(clock, 0.85);
            let now_sample = wave.trail_at(0.15);
            max_step_jump = max_step_jump.max((now_sample - prev_sample).abs());
            prev_sample = now_sample;
        }
        assert!(
            prev_sample > 0.6,
            "speech propagates along the trail: {prev_sample}"
        );
        assert!(
            max_step_jump < 0.25,
            "trail glides across bucket ticks without snapping: {max_step_jump}"
        );

        // Pausing decays smoothly rather than snapping to zero in one frame, then settles cleanly.
        let peak = wave.live;
        clock += 1.0 / 60.0;
        wave.step(clock, 0.0);
        assert!(
            wave.live > peak * 0.5 && wave.live < peak * 0.9,
            "natural decay on first silent frame: {} from {peak}",
            wave.live
        );
        for _ in 0..60 {
            clock += 1.0 / 60.0;
            wave.step(clock, 0.0);
        }
        assert_eq!(wave.live, 0.0, "live envelope settles cleanly to rest");
    }
}
