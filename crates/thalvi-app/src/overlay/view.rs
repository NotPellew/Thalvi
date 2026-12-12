//! What the overlay shows: the engine's status, the mic level and the settings turned into the
//! tone, label, line and motion every look draws.

use std::time::Duration;

use thalvi_desktop::capture::CaptureRoute;
use thalvi_desktop::device::Step;
use thalvi_desktop::theme::overlay::{Rgba, WAVE_H, module};

use crate::status::{FailureKind, Status, load_notice};

/// The overlay surface, in points; every look draws inside it.
pub const WIDTH: f32 = 460.0;
pub const HEIGHT: f32 = 200.0;

// The settled words must remain readable with every saved theme and desktop background.
pub(super) const SUBMIT_DRAFT_SURFACE: Rgba = Rgba::rgb(16, 24, 35);
pub(super) const SUBMIT_DRAFT_TEXT: Rgba = Rgba::rgb(255, 255, 255);

pub(super) const MODULE_W: f32 = 370.0;
pub(super) const MODULE_H: f32 = 84.0;
pub(super) const MODULE_X: f32 = (WIDTH - MODULE_W) / 2.0;
pub(super) const SLOT_W: f32 = MODULE_W - 2.0 * module::SLOT_X;
pub(super) const SLOT_H: f32 = MODULE_H - module::SLOT_TOP - module::SLOT_BOTTOM;
pub(super) const SLOT: (f32, f32) = (MODULE_X + module::SLOT_X, module::SLOT_TOP);
/// The cancel button, in points from the overlay's top-left corner.
pub(super) const CANCEL: (f32, f32, f32, f32) = (SLOT.0 + SLOT_W - 24.0, SLOT.1 + 6.0, 18.0, 18.0);

/// Longest target the countdown label spells out: "the focused window" needs 18.
const MAX_TARGET: usize = 18;

pub(super) fn audio_label(t3: bool, preview: bool) -> &'static str {
    match (t3, preview) {
        (true, true) => "T3 AUDIO · PREVIEW",
        (true, false) => "T3 AUDIO",
        (false, true) => "AUDIO ONLY · PREVIEW",
        (false, false) => "RECORDING AUDIO",
    }
}

pub(super) fn audio_hint(t3: bool) -> &'static str {
    if t3 {
        "Release to paste if T3 stays focused"
    } else {
        "Release to copy audio"
    }
}

const HISTORY: usize = 40;
const SAMPLE_S: f64 = 0.08;
pub(super) const FRAME: Duration = Duration::from_millis(33);
const SETTLED_FRAME: Duration = Duration::from_millis(100);
const SETTLED_BELOW: f32 = 0.015;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tone {
    Live,
    Quiet,
    Pending,
    Working,
    Done,
    Failed,
}

/// The six states Settings can preview, named exactly as the command takes them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sample {
    Live,
    Quiet,
    Working,
    Pending,
    Done,
    Failed,
}

impl std::str::FromStr for Sample {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "live" => Ok(Self::Live),
            "quiet" => Ok(Self::Quiet),
            "working" => Ok(Self::Working),
            "pending" => Ok(Self::Pending),
            "done" => Ok(Self::Done),
            "failed" => Ok(Self::Failed),
            _ => Err(
                "The overlay preview state must be live, quiet, working, pending, done or failed."
                    .to_owned(),
            ),
        }
    }
}

/// What the one line of text shows.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) enum Line {
    #[default]
    None,
    Words {
        committed: String,
        partial: String,
        caret: bool,
    },
    Notice(String),
}

/// A running countdown to an ending's action.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Countdown {
    pub(super) route: CaptureRoute,
    pub(super) target: Option<String>,
    pub(super) copies: bool,
    pub(super) total_ms: u64,
    /// When it started, on the overlay's clock.
    pub(super) started: f64,
}

/// The mic wave's recent loudness and motion, stepped by the overlay's poll.
#[derive(Clone, Debug)]
pub(super) struct Wave {
    pub(super) history: [f32; HISTORY],
    pub(super) smoothed: f32,
    pub(super) phase: f32,
    pub(super) last_frame: Option<f64>,
    pub(super) last_sample: Option<f64>,
}

impl Default for Wave {
    fn default() -> Self {
        Self {
            history: [0.0; HISTORY],
            smoothed: 0.0,
            phase: 0.0,
            last_frame: None,
            last_sample: None,
        }
    }
}

impl Wave {
    fn settled(&self, level: f32) -> bool {
        self.smoothed < SETTLED_BELOW
            && level < SETTLED_BELOW
            && self.history.iter().all(|sample| *sample < SETTLED_BELOW)
    }

    /// Advances to `now` (seconds); the time to wait for the next frame.
    fn step(&mut self, now: f64, level: f32) -> Duration {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "frame delta is clamped to 0–50 ms"
        )]
        let elapsed = self
            .last_frame
            .map_or(0.0, |last| (now - last).clamp(0.0, 0.05)) as f32;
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
        let pace = |rate: f32| 1.0 - (1.0 - rate).powf(elapsed * 60.0);
        let rate = if level > self.smoothed { 0.35 } else { 0.08 };
        self.smoothed += (level - self.smoothed) * pace(rate);
        self.phase += elapsed * (1.1 + 3.2 * self.smoothed);
        if self.settled(level) {
            SETTLED_FRAME
        } else {
            FRAME
        }
    }

    pub(super) fn amplitude(&self, x: f32, seconds: f32) -> f32 {
        let distance = (x - 0.5).abs() * 2.0;
        #[expect(clippy::cast_precision_loss, reason = "HISTORY is 40")]
        let at = (HISTORY - 1) as f32 - distance * 14.0;
        let index = at.floor();
        let share = at - index;
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "index is within 25..39"
        )]
        let index = index as usize;
        let sample = |i: usize| self.history.get(i).copied().unwrap_or(0.0);
        let recent = sample(index) * (1.0 - share) + sample(index + 1) * share;
        let breathing = 0.035 + 0.012 * (seconds * 2.2).sin();
        let envelope = (-((x - 0.5) / 0.27).powi(2)).exp();
        WAVE_H
            * 0.47
            * envelope
            * (breathing + 0.95 * (self.smoothed * (1.0 - distance * 0.6)).max(recent))
    }
}
/// What the overlay shows, fed from the engine's status, its level and the settings.
pub struct View {
    pub(super) status: Status,
    pub(super) tone: Tone,
    pub(super) label: Option<String>,
    pub(super) line: Line,
    pub(super) show_draft: bool,
    pub(super) takes_clicks: bool,
    pub(super) level: f32,
    pub(super) wave: Option<Wave>,
    pub(super) countdown: Option<Countdown>,
    pub(super) sweep: bool,
    pub(super) clock: f64,
}

impl View {
    pub fn new(takes_clicks: bool) -> Self {
        Self {
            status: Status::Paused,
            tone: Tone::Live,
            label: None,
            line: Line::None,
            show_draft: true,
            takes_clicks,
            level: 0.0,
            wave: None,
            countdown: None,
            sweep: false,
            clock: 0.0,
        }
    }

    /// A fixed view for one preview state, drawn without a recognizer.
    #[must_use]
    pub fn sample(state: Sample) -> Self {
        let mut view = Self::new(false);
        let status = match state {
            Sample::Live => Status::Capturing {
                target: None,
                committed: "Hello from Thalvi".to_owned(),
                partial: None,
                notice: None,
            },
            Sample::Quiet => Status::Pending {
                target: None,
                route: CaptureRoute::Paste,
                text: "Waiting for quiet".to_owned(),
                waiting_for_quiet: true,
                pause_ms: 2500,
                copies: false,
                final_confirmation: None,
            },
            Sample::Working => Status::Working {
                target: None,
                route: CaptureRoute::Paste,
            },
            Sample::Pending => Status::Pending {
                target: None,
                route: CaptureRoute::Paste,
                text: "Hold on".to_owned(),
                waiting_for_quiet: false,
                pause_ms: 2500,
                copies: false,
                final_confirmation: None,
            },
            Sample::Done => Status::Done {
                target: Some("kitty".to_owned()),
                route: CaptureRoute::Paste,
                notice: "Pasted.".to_owned(),
                wake_words: true,
            },
            Sample::Failed => Status::Failed {
                kind: FailureKind::Other,
                offer: None,
                notice: "The delivery failed.".to_owned(),
                headline: "Couldn't send it".to_owned(),
                causes: Vec::new(),
            },
        };
        view.set_status(status, 1.0);
        view.level = 0.5;
        if let Some(wave) = &mut view.wave {
            wave.smoothed = 0.5;
            wave.phase = 1.0;
            wave.history = [0.5; HISTORY];
        }
        view
    }

    pub fn set_draft(&mut self, show: bool) {
        self.show_draft = show;
        self.line = self.line_of(&self.status);
        if let Status::RecordingAudio {
            preview,
            paste_in_t3,
        } = &self.status
        {
            self.label = Some(audio_label(*paste_in_t3, preview.is_some() && show).to_owned());
        }
    }

    fn working(&mut self, label: &str) {
        self.tone = Tone::Working;
        self.label = Some(label.to_owned());
        self.sweep = true;
    }

    /// The tone, label and line `next` shows; whether the wave runs, and the countdown if one does.
    fn take(&mut self, next: &Status, now: f64) -> (bool, Option<Countdown>) {
        let mut wave = false;
        let mut countdown = None;
        self.line = self.line_of(next);
        match next {
            Status::Paused | Status::Listening | Status::KeyboardOnly => self.tone = Tone::Live,
            Status::Starting { loading: true, .. } | Status::Loading { .. } => {
                self.working("LOADING");
            }
            Status::RecordingAudio {
                preview,
                paste_in_t3,
            } => {
                self.tone = Tone::Live;
                self.label = Some(
                    audio_label(*paste_in_t3, preview.is_some() && self.show_draft).to_owned(),
                );
            }
            Status::Starting { .. } | Status::Capturing { .. } => {
                self.tone = Tone::Live;
                wave = true;
            }
            Status::Pending {
                target,
                route,
                waiting_for_quiet,
                pause_ms,
                copies,
                ..
            } => {
                if *waiting_for_quiet {
                    self.tone = Tone::Quiet;
                    wave = true;
                } else {
                    self.tone = Tone::Pending;
                    let started = match &self.countdown {
                        Some(running) => running.started,
                        _ => now,
                    };
                    countdown = Some(Countdown {
                        route: *route,
                        target: target.clone(),
                        copies: *copies,
                        total_ms: *pause_ms,
                        started,
                    });
                }
            }
            Status::Writing { .. } => self.working("WRITING…"),
            Status::Thinking { .. } => self.working("THINKING…"),
            Status::StartingChat { again: false, .. } => self.working("STARTING MODEL…"),
            Status::StartingChat { again: true, .. } => self.working("RESTARTING MODEL…"),
            Status::Transcribing { .. } => self.working("TRANSCRIBING…"),
            Status::Finishing { .. } => self.working("FINISHING…"),
            Status::CleaningUp { .. } => self.working("CLEANING UP…"),
            Status::Working { .. } => self.working("WORKING"),
            Status::Done { .. } => self.tone = Tone::Done,
            Status::Failed { kind, .. } => {
                self.tone = Tone::Failed;
                self.label = Some(
                    match kind {
                        FailureKind::Delivery => "NOT SENT",
                        FailureKind::Recognizer | FailureKind::Other => "FAILED",
                    }
                    .to_owned(),
                );
            }
        }
        (wave, countdown)
    }

    /// Takes in a new status at `now` on the overlay's clock.
    pub fn set_status(&mut self, next: Status, now: f64) {
        self.clock = now;
        self.label = None;
        self.sweep = false;
        let (wave, countdown) = self.take(&next, now);
        self.wave = match (wave, self.wave.take()) {
            (true, Some(running)) => Some(running),
            (true, None) => Some(Wave::default()),
            (false, _) => None,
        };
        self.countdown = countdown;
        self.status = next;
        if let Some(running) = &self.countdown {
            self.label = Some(countdown_label(running, self.left_ms(running)));
        }
    }

    /// The line `status` shows with the draft switch as it is now.
    fn line_of(&self, status: &Status) -> Line {
        let required = status.requires_final_preview();
        let words = |committed: &str, partial: &str, caret| {
            if self.show_draft || required {
                Line::Words {
                    committed: committed.to_owned(),
                    partial: partial.to_owned(),
                    caret,
                }
            } else {
                Line::None
            }
        };
        match status {
            Status::Capturing {
                notice: Some(notice),
                ..
            }
            | Status::Loading { notice, .. } => Line::Notice(notice.clone()),
            Status::RecordingAudio {
                preview: Some(text),
                ..
            } if self.show_draft && !text.is_empty() => words("", text, false),
            Status::RecordingAudio { paste_in_t3, .. } => {
                Line::Notice(audio_hint(*paste_in_t3).to_owned())
            }
            Status::Starting { loading: true, .. } => Line::Notice(load_notice(Step::Reading)),
            Status::Capturing {
                committed, partial, ..
            } => words(committed, partial.as_deref().unwrap_or_default(), true),
            Status::Pending { text, .. } => words(text, "", false),
            Status::Writing { text, .. } => words(text, "", true),
            Status::Failed { headline, .. } => Line::Notice(headline.clone()),
            // The words of the status before it stay while it works.
            Status::Working { .. } => match &self.line {
                Line::Words { .. } if !self.show_draft => Line::None,
                line => line.clone(),
            },
            _ => Line::None,
        }
    }

    pub(super) fn left_ms(&self, countdown: &Countdown) -> u64 {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "negative deltas become zero; drop sub-ms precision and saturate past u64 before subtracting"
        )]
        let elapsed = ((self.clock - countdown.started) * 1000.0).max(0.0) as u64;
        countdown
            .total_ms
            .saturating_sub(elapsed)
            .min(countdown.total_ms)
    }

    pub fn cancellable(&self) -> bool {
        self.takes_clicks
            && matches!(
                self.status,
                Status::Starting { .. }
                    | Status::Capturing { .. }
                    | Status::RecordingAudio { .. }
                    | Status::Pending { .. }
                    | Status::Writing { .. }
                    | Status::CleaningUp { .. }
                    | Status::Thinking { .. }
                    | Status::StartingChat { .. }
            )
    }

    /// Whether a blinking caret shows now: for the first half of every second.
    pub(super) fn caret_on(&self) -> bool {
        self.clock % 1.0 < 0.5
    }

    pub fn animating(&self) -> bool {
        self.wave.is_some() || self.countdown.is_some() || self.sweep
    }
}

impl View {
    /// Steps the wave, the countdown and the sweep to `clock` with the mic at `level`; how long
    /// until the next frame, or `None` while nothing moves.
    pub fn poll(&mut self, clock: f64, level: f32) -> Option<Duration> {
        if !self.animating() {
            return None;
        }
        self.clock = clock;
        let level = if self.wave.is_some() {
            level.clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.level = level;
        let next = self
            .wave
            .as_mut()
            .map_or(FRAME, |wave| wave.step(clock, level));
        if let Some(running) = self.countdown.clone() {
            self.label = Some(countdown_label(&running, self.left_ms(&running)));
        }
        Some(next)
    }
}

pub(super) fn copies_text(route: CaptureRoute, copies: bool) -> bool {
    copies && route != CaptureRoute::Task
}

/// The action, its target, and whole seconds rounded up.
/// The committed words with the space that parts them from the partial, when both have words.
pub(crate) fn spaced(committed: &str, partial: &str) -> String {
    if committed.is_empty() || partial.is_empty() {
        committed.to_owned()
    } else {
        format!("{committed} ")
    }
}

pub(super) fn countdown_label(countdown: &Countdown, left_ms: u64) -> String {
    let seconds = left_ms.div_ceil(1000).max(1);
    let to = countdown.target.as_deref().map(|target| {
        let named = target.to_uppercase();
        if named.chars().count() > MAX_TARGET {
            format!(
                "{}…",
                named.chars().take(MAX_TARGET - 1).collect::<String>()
            )
        } else {
            named
        }
    });
    let action = if copies_text(countdown.route, countdown.copies) {
        "COPY".to_owned()
    } else {
        match (countdown.route, to) {
            (CaptureRoute::Paste, None) => "PASTE".to_owned(),
            (CaptureRoute::Paste, Some(to)) => format!("PASTE INTO {to}"),
            (CaptureRoute::Write, None) => "WRITE".to_owned(),
            (CaptureRoute::Write, Some(to)) => format!("WRITE FOR {to}"),
            (CaptureRoute::Submit, None) => "SEND".to_owned(),
            (CaptureRoute::Submit, Some(to)) => format!("SEND TO {to}"),
            (CaptureRoute::Task, _) => "TASK".to_owned(),
        }
    };
    format!("{action} IN {seconds} s")
}

/// What the slot says once a delivery finished.
pub(super) fn done_message(route: CaptureRoute, target: Option<&str>, notice: &str) -> String {
    match target {
        Some(target) if route != CaptureRoute::Task => {
            let verb = if matches!(route, CaptureRoute::Paste | CaptureRoute::Write) {
                "Pasted into"
            } else {
                "Sent to"
            };
            format!("✓ {verb} {target}. {notice}")
        }
        _ => format!("✓ {notice}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counting(route: CaptureRoute, target: Option<&str>, copies: bool) -> Countdown {
        Countdown {
            route,
            target: target.map(str::to_owned),
            copies,
            total_ms: 2500,
            started: 0.0,
        }
    }

    #[test]
    fn the_countdown_names_the_action_and_its_target_in_whole_seconds_rounded_up() {
        let cases = [
            (
                CaptureRoute::Paste,
                Some("kitty"),
                false,
                2500,
                "PASTE INTO KITTY IN 3 s",
            ),
            (
                CaptureRoute::Submit,
                Some("a-very-long-window"),
                false,
                1000,
                "SEND TO A-VERY-LONG-WINDOW IN 1 s",
            ),
            (
                CaptureRoute::Submit,
                Some("the focused window"),
                false,
                2500,
                "SEND TO THE FOCUSED WINDOW IN 3 s",
            ),
            (
                CaptureRoute::Paste,
                Some("the focused window"),
                false,
                2500,
                "PASTE INTO THE FOCUSED WINDOW IN 3 s",
            ),
            (
                CaptureRoute::Paste,
                Some("powershell"),
                false,
                2500,
                "PASTE INTO POWERSHELL IN 3 s",
            ),
            (CaptureRoute::Write, None, false, 1, "WRITE IN 1 s"),
            (CaptureRoute::Paste, Some("kitty"), true, 0, "COPY IN 1 s"),
            (CaptureRoute::Task, Some("kitty"), true, 2000, "TASK IN 2 s"),
        ];
        for (route, target, copies, left, expected) in cases {
            assert_eq!(
                countdown_label(&counting(route, target, copies), left),
                expected
            );
        }
    }

    #[test]
    fn a_countdown_keeps_its_start_while_the_pending_status_updates() {
        let pending = |quiet: bool| Status::Pending {
            target: None,
            route: CaptureRoute::Paste,
            text: "hello".to_owned(),
            waiting_for_quiet: quiet,
            pause_ms: 2500,
            copies: false,
            final_confirmation: None,
        };
        let mut view = View::new(false);
        view.set_status(pending(false), 1.0);
        view.set_status(pending(false), 2.0);
        assert_eq!(view.label.as_deref(), Some("PASTE IN 2 s"));
        view.set_status(pending(true), 3.0);
        view.set_status(pending(false), 4.0);
        assert_eq!(view.label.as_deref(), Some("PASTE IN 3 s"));
    }

    #[test]
    fn a_status_names_its_work_or_its_failure_in_the_label_and_tone() {
        let target = || Some("kitty".to_owned());
        let failed = |kind| Status::Failed {
            kind,
            offer: None,
            notice: String::new(),
            headline: "The headline".to_owned(),
            causes: Vec::new(),
        };
        for (status, label, tone) in [
            (
                Status::Writing {
                    target: target(),
                    text: String::new(),
                },
                "WRITING…",
                Tone::Working,
            ),
            (
                Status::Thinking { target: target() },
                "THINKING…",
                Tone::Working,
            ),
            (
                Status::StartingChat {
                    target: target(),
                    again: false,
                },
                "STARTING MODEL…",
                Tone::Working,
            ),
            (
                Status::StartingChat {
                    target: target(),
                    again: true,
                },
                "RESTARTING MODEL…",
                Tone::Working,
            ),
            (failed(FailureKind::Delivery), "NOT SENT", Tone::Failed),
            (failed(FailureKind::Recognizer), "FAILED", Tone::Failed),
            (failed(FailureKind::Other), "FAILED", Tone::Failed),
        ] {
            let mut view = View::new(false);
            view.set_status(status.clone(), 0.0);
            assert_eq!(
                (view.label.as_deref(), view.tone),
                (Some(label), tone),
                "{status:?}"
            );
        }
    }

    #[test]
    fn a_delivery_names_where_the_words_went() {
        assert_eq!(
            done_message(CaptureRoute::Write, Some("kitty"), "Done."),
            "✓ Pasted into kitty. Done."
        );
        assert_eq!(
            done_message(CaptureRoute::Submit, Some("kitty"), "Done."),
            "✓ Sent to kitty. Done."
        );
        assert_eq!(
            done_message(CaptureRoute::Paste, Some("the focused window"), "Done."),
            "✓ Pasted into the focused window. Done."
        );
        assert_eq!(
            done_message(CaptureRoute::Submit, Some("the focused window"), "Done."),
            "✓ Sent to the focused window. Done."
        );
        assert_eq!(
            done_message(CaptureRoute::Task, Some("kitty"), "Opened."),
            "✓ Opened."
        );
    }
    #[test]
    fn the_wave_shows_new_sound_at_its_centre_moves_older_sound_outwards_and_stays_in_its_strip() {
        let heard = |age: usize| {
            let mut wave = Wave::default();
            wave.history[HISTORY - 1 - age] = 1.0;
            wave
        };
        #[expect(clippy::cast_precision_loss, reason = "small counts")]
        let out = |age: usize| age as f32 / 28.0;
        let newest = heard(0);
        assert!(newest.amplitude(0.5, 0.0) > 2.0 * newest.amplitude(0.5 + out(4), 0.0));
        let older = heard(4);
        for side in [0.5 - out(4), 0.5 + out(4)] {
            assert!(
                older.amplitude(side, 0.0) > 2.0 * older.amplitude(0.5, 0.0),
                "{side}"
            );
            assert!(
                older.amplitude(side, 0.0) > 2.0 * older.amplitude(0.5 + out(8), 0.0),
                "{side}"
            );
        }
        assert!(
            (older.amplitude(0.5 - out(4), 0.0) - older.amplitude(0.5 + out(4), 0.0)).abs() < 1e-4
        );
        let between = older.amplitude(0.5 + out(3) + out(1) / 2.0, 0.0);
        assert!(
            between > older.amplitude(0.5 + out(3), 0.0)
                && between < older.amplitude(0.5 + out(4), 0.0)
        );
        let loud = Wave {
            history: [1.0; HISTORY],
            smoothed: 1.0,
            ..Wave::default()
        };
        let peak = loud.amplitude(0.5, 0.0);
        assert!(peak > 0.4 * WAVE_H && peak <= WAVE_H / 2.0, "{peak}");
        let quiet = Wave::default();
        assert!(quiet.amplitude(0.5, 0.0) > 0.0 && quiet.amplitude(0.5, 0.0) < 0.05 * WAVE_H);
    }
    #[test]
    fn the_wave_samples_the_level_once_per_period_and_refills_after_a_gap() {
        let mut wave = Wave::default();
        let newest = |wave: &Wave, n: usize| wave.history[HISTORY - n..].to_vec();
        wave.step(0.0, 0.2);
        assert!(
            wave.history
                .iter()
                .all(|sample| (sample - 0.2).abs() < 1e-6)
        );
        wave.step(0.05, 0.9);
        assert_eq!(newest(&wave, 1), [0.2], "less than a period later");
        wave.step(0.17, 0.9);
        assert_eq!(newest(&wave, 3), [0.2, 0.9, 0.9], "two periods later");
        wave.step(0.25, 0.4);
        assert_eq!(
            newest(&wave, 3),
            [0.9, 0.9, 0.4],
            "counted from the last sample, not the last frame"
        );
        wave.step(10.0, 0.7);
        assert!(
            wave.history
                .iter()
                .all(|sample| (sample - 0.7).abs() < 1e-6),
            "after a gap"
        );
        wave.step(10.09, 0.3);
        assert_eq!(
            newest(&wave, 2),
            [0.7, 0.3],
            "periods restart at the gap's end"
        );
        let mut late = Wave::default();
        late.step(0.0, 0.2);
        late.step(10.05, 0.7);
        late.step(10.17, 0.3);
        assert_eq!(
            newest(&late, 2),
            [0.7, 0.3],
            "counted from the gap's end, not from whole periods before it"
        );
    }

    #[test]
    fn the_wave_rises_quickly_falls_slowly_and_swings_faster_when_loud() {
        let run = |from: f32, level: f32| {
            let mut wave = Wave {
                smoothed: from,
                ..Wave::default()
            };
            for frame in 0..4 {
                wave.step(f64::from(frame) / 30.0, level);
            }
            wave
        };
        let (rising, falling) = (run(0.0, 1.0), run(1.0, 0.0));
        assert!(rising.smoothed > 0.9, "rose to {}", rising.smoothed);
        assert!(
            falling.smoothed > 0.55 && falling.smoothed < 0.7,
            "fell to {}",
            falling.smoothed
        );
        let quiet = run(0.0, 0.0);
        assert!((quiet.phase - 1.1 * 0.1).abs() < 1e-4, "{}", quiet.phase);
        assert!(rising.phase > 2.0 * quiet.phase);
        let mut late = Wave::default();
        late.step(0.0, 1.0);
        late.step(5.0, 1.0);
        assert!(
            late.smoothed > 0.7 && late.smoothed < 0.75,
            "a late frame counts as a short one: {}",
            late.smoothed
        );
    }

    #[test]
    fn the_wave_slows_its_frames_only_once_everything_is_quiet() {
        let mut wave = Wave::default();
        assert_eq!(wave.step(0.0, 0.0), SETTLED_FRAME);
        assert_eq!(
            wave.step(0.033, SETTLED_BELOW),
            FRAME,
            "a level at the threshold moves"
        );
        let mut clock = 0.1;
        let mut quiet_until = |wave: &mut Wave, until: f64| {
            let mut frame = FRAME;
            while clock < until {
                clock += 1.0 / 30.0;
                frame = wave.step(clock, 0.0);
            }
            frame
        };
        wave.step(0.1, 0.8);
        assert_eq!(
            quiet_until(&mut wave, 2.0),
            FRAME,
            "the history still holds the sound"
        );
        assert_eq!(quiet_until(&mut wave, 6.0), SETTLED_FRAME);
    }

    #[test]
    fn the_line_shows_a_notice_always_and_the_words_only_with_the_draft_on() {
        let capturing = |notice: Option<&str>| Status::Capturing {
            target: None,
            committed: "hello".to_owned(),
            partial: Some("wor".to_owned()),
            notice: notice.map(str::to_owned),
        };
        let pending = Status::Pending {
            target: None,
            route: CaptureRoute::Paste,
            text: "hello".to_owned(),
            waiting_for_quiet: false,
            pause_ms: 2000,
            copies: false,
            final_confirmation: None,
        };
        let writing = Status::Writing {
            target: None,
            text: "hello".to_owned(),
        };
        let words = |committed: &str, partial: &str, caret| Line::Words {
            committed: committed.to_owned(),
            partial: partial.to_owned(),
            caret,
        };
        let cases = [
            (
                capturing(Some("Speak up")),
                false,
                Line::Notice("Speak up".to_owned()),
            ),
            // High risk: #986 — with the draft on, a notice still hides the words while capturing.
            (
                capturing(Some("Speak up")),
                true,
                Line::Notice("Speak up".to_owned()),
            ),
            (
                Status::RecordingAudio {
                    paste_in_t3: false,
                    preview: Some("private".to_owned()),
                },
                true,
                words("", "private", false),
            ),
            (
                Status::RecordingAudio {
                    paste_in_t3: false,
                    preview: Some("private".to_owned()),
                },
                false,
                Line::Notice("Release to copy audio".to_owned()),
            ),
            (
                Status::RecordingAudio {
                    paste_in_t3: true,
                    preview: None,
                },
                true,
                Line::Notice("Release to paste if T3 stays focused".to_owned()),
            ),
            (capturing(None), false, Line::None),
            (capturing(None), true, words("hello", "wor", true)),
            (pending.clone(), true, words("hello", "", false)),
            (pending, false, Line::None),
            (writing.clone(), true, words("hello", "", true)),
            (writing, false, Line::None),
        ];
        for (status, draft, line) in cases {
            let mut view = View::new(false);
            view.set_draft(draft);
            view.set_status(status.clone(), 0.0);
            assert_eq!(view.line, line, "{status:?} draft {draft}");
        }
    }

    #[test]
    fn flipping_the_draft_switch_rebuilds_the_current_line_and_nothing_else_and_clears_the_words_a_working_delivery_keeps()
     {
        let words = |committed: &str, partial: &str, caret| Line::Words {
            committed: committed.to_owned(),
            partial: partial.to_owned(),
            caret,
        };
        let pending = Status::Pending {
            target: None,
            route: CaptureRoute::Paste,
            text: "hello".to_owned(),
            waiting_for_quiet: false,
            pause_ms: 2000,
            copies: false,
            final_confirmation: None,
        };
        let capturing = Status::Capturing {
            target: None,
            committed: "hello".to_owned(),
            partial: Some("wor".to_owned()),
            notice: None,
        };
        let writing = Status::Writing {
            target: None,
            text: "hello".to_owned(),
        };
        for (status, shown) in [
            (pending, words("hello", "", false)),
            (capturing, words("hello", "wor", true)),
            (writing, words("hello", "", true)),
        ] {
            let mut view = View::new(false);
            view.set_status(status.clone(), 0.0);
            view.poll(0.5, 0.0);
            let timing = |view: &View| (view.tone, view.label.clone(), view.countdown.clone());
            let before = timing(&view);
            assert_eq!(view.line, shown, "{status:?}");
            view.set_draft(false);
            assert_eq!(view.line, Line::None, "{status:?} off");
            view.set_draft(true);
            assert_eq!(view.line, shown, "{status:?} on again");
            assert_eq!(timing(&view), before, "{status:?}");
        }

        let mut view = View::new(false);
        view.set_status(
            Status::Writing {
                target: None,
                text: "hello".to_owned(),
            },
            0.0,
        );
        view.set_status(
            Status::Working {
                target: None,
                route: CaptureRoute::Paste,
            },
            0.0,
        );
        assert_ne!(view.line, Line::None);
        view.set_draft(false);
        assert_eq!(view.line, Line::None);
    }

    #[test]
    fn the_view_animates_while_its_wave_countdown_or_sweep_moves() {
        let pending = Status::Pending {
            target: None,
            route: CaptureRoute::Paste,
            text: String::new(),
            waiting_for_quiet: false,
            pause_ms: 2000,
            copies: false,
            final_confirmation: None,
        };
        let working = Status::Working {
            target: None,
            route: CaptureRoute::Paste,
        };
        let done = Status::Done {
            target: None,
            route: CaptureRoute::Paste,
            notice: String::new(),
            wake_words: true,
        };
        for (status, animating) in [
            (
                Status::Starting {
                    target: None,
                    loading: false,
                },
                true,
            ),
            (pending, true),
            (working, true),
            (done, false),
            (Status::Listening, false),
        ] {
            let mut view = View::new(false);
            view.set_status(status.clone(), 0.0);
            assert_eq!(view.animating(), animating, "{status:?}");
        }
    }

    #[test]
    fn a_dictation_waiting_for_the_speech_model_says_so_and_can_still_be_cancelled() {
        let mut view = View::new(true);
        view.set_status(
            Status::Starting {
                target: None,
                loading: true,
            },
            0.0,
        );
        assert_eq!(view.label.as_deref(), Some("LOADING"));
        assert_eq!(
            view.line,
            Line::Notice("Loading the speech model.".to_owned())
        );
        assert!(view.animating());
        assert!(view.cancellable());
    }

    #[test]
    fn a_caret_shows_for_the_first_half_of_every_second() {
        for (clock, on) in [(0.2, true), (0.5, false), (0.7, false), (1.2, true)] {
            let mut view = View::new(false);
            view.clock = clock;
            assert_eq!(view.caret_on(), on, "{clock}");
        }
    }

    #[test]
    fn a_space_parts_the_committed_words_from_the_partial_only_when_both_have_words() {
        for (committed, partial, spaced_out) in [
            ("hello", "wor", "hello "),
            ("hello", "", "hello"),
            ("", "wor", ""),
            ("", "", ""),
        ] {
            assert_eq!(spaced(committed, partial), spaced_out);
        }
    }
}
