//! Motion behavior tests for live dictation ribbons, recording waveforms and onset wakeups.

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

#[test]
fn live_ribbons_breathe_at_idle_grow_on_quiet_speech_and_dim_after_speech() {
    let mut text = Text::new();
    for (look_kind, is_dark) in [
        (Look::Plain, true),
        (Look::Plain, false),
        (Look::Neon, true),
        (Look::Neon, false),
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
            let mut frame = OverlayFrame::default();
            canvas.frame_into(&mut frame);
            frame
        };

        let silent = render(0.0, 0.0);
        let idle = render(0.25, 0.05);
        let mut clock = 0.25;
        let mut advance = |level| {
            clock += 1.0 / 60.0;
            render(clock, level)
        };
        let columns = usize::try_from(silent.width).unwrap();
        let changed = |frame: &OverlayFrame, rows: std::ops::Range<usize>| {
            frame
                .bgra
                .as_chunks::<4>()
                .0
                .chunks_exact(columns)
                .zip(silent.bgra.as_chunks::<4>().0.chunks_exact(columns))
                .enumerate()
                .filter(|(y, _)| rows.contains(y))
                .flat_map(|(_, (a, b))| a.iter().zip(b))
                .filter(|(a, b)| a.iter().zip(*b).any(|(l, r)| l.abs_diff(*r) > 24))
                .count()
        };
        let outside_idle = |f| changed(f, 26..40) + changed(f, 48..62);
        assert!(changed(&idle, 40..48) > 0, "listening ribbons should drift");
        assert_eq!(
            outside_idle(&idle),
            0,
            "room noise must not light the rim or lift the wave"
        );

        let mut quiet = advance(0.2);
        for _ in 0..24 {
            quiet = advance(0.2);
        }
        let wings = |f| changed(f, 33..40) + changed(f, 48..55);
        assert!(
            wings(&quiet) > 5,
            "soft speech at -50 dBFS should lift the ribbons beyond idle"
        );
        for _ in 0..60 {
            advance(0.0);
        }
        let mut onset = advance(0.85);
        for _ in 0..2 {
            onset = advance(0.85);
        }
        let mut speech = advance(0.85);
        for _ in 0..19 {
            speech = advance(0.85);
        }
        let glow = changed(&speech, 26..28) + changed(&speech, 60..62);
        assert!(
            glow > 12,
            "{look_kind:?} dark={is_dark}: the rim should light up on speech"
        );
        assert!(
            wings(&speech) > wings(&quiet),
            "keep headroom for louder speech"
        );
        let peak = changed(&speech, 33..55);
        let rise = changed(&onset, 33..55);
        assert!(
            rise > 10 && peak > rise,
            "{look_kind:?}: {rise} on onset, {peak} in speech"
        );
        let decay = advance(0.0);
        assert_ne!(decay.bgra, speech.bgra);
        assert!(
            changed(&decay, 33..55) > 50,
            "the first quiet frame should still show the trail"
        );
        let mut final_pixels = decay;
        for _ in 0..80 {
            final_pixels = advance(0.0);
        }
        assert_eq!(
            outside_idle(&final_pixels),
            0,
            "return to a dim, narrow wave"
        );
        assert!(changed(&final_pixels, 40..48) > 0);
    }
}

#[test]
fn recording_ribbons_glide_between_audio_ticks_and_settle_calmly_in_silence() {
    for (look, dark) in [(Look::Plain, true), (Look::Gunmetal, true)] {
        let mut painter = Painter::new(1.0, Arc::new(Style::of(look)), dark).unwrap();
        let mut shown = View::new(false);
        shown.set_status(recording(), 0.0);
        let mut clock = 0.0;
        shown.poll(clock, 0.0);
        let silent = painter.draw(&shown, clock).bgra.clone();

        clock = 0.3;
        shown.poll(clock, 0.04);
        assert!(
            painter.draw(&shown, clock).bgra != silent,
            "{look:?}: a quiet recording should breathe"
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
        let resting = painter.draw(&shown, clock).bgra.clone();
        clock += 0.3;
        shown.poll(clock, 0.0);
        assert!(
            painter.draw(&shown, clock).bgra != resting,
            "{look:?}: breathing resumes after speech"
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

#[test]
fn the_voice_strip_flows_through_changes_in_syllable_volume() {
    use super::aurora::{Aurora, Mode};
    let mut canvas = Canvas::new(72.0, 24.0, 1.0).unwrap();
    let mut frame = OverlayFrame::default();
    for mode in [Mode::Recording, Mode::Dictation] {
        let mut wave = view::Wave::default();
        let mut previous = Vec::<u32>::new();
        let mut clock = 0.0;
        // The microphone supplies one loudness value per 80 ms, five active frames.
        for level in [0.85, 0.95, 0.48, 0.98, 0.55, 0.9, 0.0, 0.85, 0.95] {
            for _ in 0..5 {
                clock += wave.step(clock, level).as_secs_f64();
                canvas.clear();
                Aurora::new(&wave, mode, overlay::neon::JADE_DARK).marks(
                    &mut canvas,
                    (0.0, 12.0),
                    10.0,
                );
                canvas.frame_into(&mut frame);
                let alpha = frame
                    .bgra
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|p| u32::from(p[3]))
                    .collect::<Vec<_>>();
                assert!(
                    (1..70).all(|x| alpha[x..].iter().step_by(72).any(|&a| a > 0)),
                    "the strip should be continuous without a detached dot"
                );
                let lost = previous
                    .iter()
                    .zip(&alpha)
                    .map(|(&old, &now)| old.saturating_sub(now))
                    .sum::<u32>();
                assert!(
                    lost * 5 <= previous.iter().sum::<u32>(),
                    "more than a fifth of the ribbon disappeared in a frame at {clock}s"
                );
                previous = alpha;
            }
        }
    }
}
