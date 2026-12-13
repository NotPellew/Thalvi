//! Motion behavior tests for live dictation bars, recording waveforms and onset wakeups.

use std::sync::Arc;
use std::time::Duration;

use thalvi_desktop::config::Look;
use thalvi_desktop::host::{HostError, OverlayFrame};
use thalvi_desktop::theme::{Style, overlay};

use super::neon::Neon;
use super::paint::{Canvas, Text};
use super::painter::Painter;
use super::view::{HEIGHT, View, WIDTH};
use super::{Message, Overlaying, Surface, view};
use crate::status::Status;

#[derive(Default)]
struct SpySurface {
    calls: Vec<&'static str>,
}

impl Surface for SpySurface {
    fn place(&mut self) -> Result<f32, HostError> {
        Ok(1.0)
    }

    fn show(&mut self, _: &OverlayFrame) -> Result<(), HostError> {
        self.calls.push("show");
        Ok(())
    }

    fn present(&mut self, _: &OverlayFrame) -> Result<(), HostError> {
        self.calls.push("present");
        Ok(())
    }

    fn hide(&mut self) {
        self.calls.push("hide");
    }
}

fn capturing() -> Status {
    Status::Capturing {
        target: None,
        committed: String::new(),
        partial: None,
        notice: None,
    }
}

fn recording() -> Status {
    Status::RecordingAudio {
        preview: Some(String::new()),
        paste_in_t3: true,
    }
}

fn pixels(canvas: &Canvas) -> Vec<[u8; 4]> {
    let mut frame = OverlayFrame::default();
    canvas.frame_into(&mut frame);
    frame.bgra.as_chunks::<4>().0.to_vec()
}

#[test]
fn neons_live_bars_ripple_outwards_on_speech_decay_naturally_and_stay_still_in_silence() {
    let mut text = Text::new();
    for (look_kind, is_dark) in [
        (Look::Plain, true),
        (Look::Plain, false),
        (Look::Neon, true),
    ] {
        let theme = overlay::Neon::resolve(&Style::of(look_kind), is_dark);
        let mut neon = Neon::new(theme);
        let mut shown = View::new(false);
        shown.set_draft(false);
        shown.set_status(capturing(), 0.0);
        let mut render = |clock: f64, level: f32| {
            shown.poll(clock, level);
            let mut canvas = Canvas::new(WIDTH, HEIGHT, 1.0).unwrap();
            neon.draw(&mut canvas, &mut text, &shown);
            (pixels(&canvas), neon.bars)
        };

        let (silent_a, bars_a) = render(0.0, 0.0);
        let (silent_b, bars_b) = render(0.25, 0.05);
        assert_eq!(bars_a, [0.0; overlay::neon::BARS]);
        assert_eq!(bars_b, [0.0; overlay::neon::BARS]);
        assert_eq!(
            silent_a, silent_b,
            "{look_kind:?} dark={is_dark}: silence and room floor must not animate"
        );

        let mut clock = 0.25;
        let mut bars = [0.0; overlay::neon::BARS];
        for _ in 0..3 {
            clock += 1.0 / 60.0;
            bars = render(clock, 0.85).1;
        }
        assert!(
            bars[4] > 0.25 && bars[4] > bars[0] * 2.0,
            "{look_kind:?} dark={is_dark}: centre leads onset: {bars:?}"
        );

        for _ in 0..20 {
            clock += 1.0 / 60.0;
            bars = render(clock, 0.85).1;
        }
        let peak_centre = bars[4];
        assert!(
            bars[0] > 0.15 && peak_centre > 0.55,
            "{look_kind:?} dark={is_dark}: bars alive during speech: {bars:?}"
        );

        clock += 1.0 / 60.0;
        let (_, after_one) = render(clock, 0.0);
        assert!(
            after_one[4] > 0.3 && after_one[4] < peak_centre,
            "{look_kind:?} dark={is_dark}: natural decay after one silent frame: {} from {peak_centre}",
            after_one[4]
        );
        let mut final_pixels = Vec::new();
        for _ in 0..80 {
            clock += 1.0 / 60.0;
            let (frame, settled) = render(clock, 0.0);
            final_pixels = frame;
            bars = settled;
        }
        assert_eq!(bars, [0.0; overlay::neon::BARS]);
        assert_eq!(
            final_pixels, silent_a,
            "{look_kind:?} dark={is_dark}: returns cleanly to exact silent frame"
        );
    }
}

#[test]
fn recording_bars_glide_between_audio_ticks_and_settle_calmly_in_silence() {
    for (look, dark) in [(Look::Plain, true), (Look::Gunmetal, true)] {
        let mut painter = Painter::new(1.0, Arc::new(Style::of(look)), dark).unwrap();
        let mut shown = View::new(false);
        shown.set_status(recording(), 0.0);
        let mut clock = 0.0;
        shown.poll(clock, 0.0);
        let silent = painter.draw(&shown, clock).bgra.clone();

        clock = 0.3;
        shown.poll(clock, 0.04);
        assert_eq!(
            painter.draw(&shown, clock).bgra,
            silent,
            "{look:?}: quiet recording must stay still"
        );

        for _ in 0..12 {
            clock += 1.0 / 60.0;
            shown.poll(clock, 0.9);
        }
        clock += 1.0 / 60.0;
        shown.poll(clock, 0.0);
        let decay_a = painter.draw(&shown, clock).bgra.clone();
        clock += 1.0 / 60.0;
        shown.poll(clock, 0.0);
        let decay_b = painter.draw(&shown, clock).bgra.clone();
        assert_ne!(
            decay_a, decay_b,
            "{look:?}: recording waveform should glide smoothly every 16 ms frame"
        );

        for _ in 0..120 {
            clock += 1.0 / 60.0;
            shown.poll(clock, 0.0);
        }
        assert_eq!(
            painter.draw(&shown, clock).bgra,
            silent,
            "{look:?}: recording waveform settles back to calm silence"
        );
    }
}

#[test]
fn a_settled_wave_wakes_immediately_when_speech_arrives() {
    let start = std::time::Instant::now();
    let at = |ms: u64| start + Duration::from_millis(ms);
    let mut painter = Painter::new(1.0, Arc::new(Style::of(Look::Plain)), true).unwrap();
    let mut surface = SpySurface::default();
    let mut overlay = Overlaying::new(false, start);
    overlay.take(Message::Status(Box::new(capturing())), at(0));
    overlay.settle(&mut surface, &mut painter, 0.0, at(0));
    assert_eq!(surface.calls, ["show"]);

    overlay.wake_for_level(0.0);
    overlay.settle(&mut surface, &mut painter, 0.0, at(10));
    assert_eq!(surface.calls, ["show"]);

    overlay.wake_for_level(0.75);
    overlay.settle(&mut surface, &mut painter, 0.75, at(12));
    assert_eq!(surface.calls, ["show", "present"]);
    assert_eq!(overlay.deadline(), Some(at(12) + view::FRAME));
}
