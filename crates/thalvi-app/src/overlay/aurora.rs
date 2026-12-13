//! Aurora's three voice-driven ribbons, recording light and travelling pill highlights.

use std::f32::consts::PI;

use thalvi_desktop::theme::overlay::{Module, TAG, WAVE_H, neon as art};

use super::paint::{Canvas, Fill, Layout, Rgba, Text};
use super::view::{SLOT, SLOT_W, Wave};

#[derive(Clone, Copy)]
pub(super) enum Mode {
    Recording,
    Dictation,
}

pub(super) struct Aurora<'a> {
    wave: &'a Wave,
    mode: Mode,
    colors: [Rgba; 4],
    strength: f32,
}

impl<'a> Aurora<'a> {
    pub(super) fn new(wave: &'a Wave, mode: Mode, colors: [Rgba; 4]) -> Self {
        let strength = wave.live
            + 0.72 * wave.trail_at(0.09)
            + 0.55 * wave.trail_at(0.16)
            + 0.4 * wave.trail_at(0.32)
            + 0.12 * wave.trail_at(0.41);
        Self {
            wave,
            mode,
            colors,
            strength: ((strength - 0.018) * 1.25).clamp(0.0, 1.0),
        }
    }

    fn phase(&self) -> f32 {
        match self.mode {
            Mode::Recording => -self.wave.phase,
            Mode::Dictation => self.wave.phase,
        }
    }

    pub(super) fn rim(&self, canvas: &mut Canvas, (x, y, w, h): (f32, f32, f32, f32)) {
        let volume = (self.wave.live * 0.68
            + self.wave.trail_at(0.11) * 0.4
            + self.wave.trail_at(0.24) * 0.22)
            .min(1.0);
        if volume == 0.0 {
            return;
        }
        let ink = self.colors[3];
        let phase = -self.phase() * 0.69;
        for (height, offset) in [(y + 0.6, phase.sin()), (y + h - 0.6, (phase - 0.8).cos())] {
            let start = (x + h * 0.5, height);
            let end = (x + w - h * 0.5, height);
            let stops = [
                (0.0, ink.alpha(0.0)),
                (0.5 + 0.37 * offset, ink.alpha(volume)),
                (1.0, ink.alpha(0.0)),
            ];
            let light = Fill::Linear {
                from: start,
                to: end,
                stops: &stops,
            };
            canvas.stroke(&[start, end], 1.2, &light);
        }
    }

    pub(super) fn marks(&self, canvas: &mut Canvas, (left, middle): (f32, f32), gap: f32) {
        let dot = self.colors[3];
        let radius = art::DOT / 2.0;
        let centre = left + radius;
        let disk = |r: f32| (centre - r, middle - r, r * 2.0, r * 2.0);
        match self.mode {
            Mode::Recording => {
                canvas.outline(disk(radius + 1.0), radius + 1.0, dot, 1.5);
                canvas.rect(disk(3.0), 3.0, &Fill::Solid(dot));
            }
            Mode::Dictation => {
                canvas.rect(disk(radius), radius, &Fill::Solid(dot));
            }
        }
        let x = left + art::DOT + gap;
        let fade = (self.strength * 5.0).min(1.0);
        if fade < 1.0 {
            let dots = Fill::Solid(dot.faded(1.0 - fade));
            for i in 0..13u8 {
                canvas.rect((x + 4.0 * f32::from(i), middle - 1.5, 3.0, 3.0), 1.5, &dots);
            }
        }
        if fade > 0.0 {
            self.ribbons(canvas, x, middle, fade);
        }
    }

    fn ribbons(&self, canvas: &mut Canvas, x: f32, middle: f32, fade: f32) {
        const STEPS: u8 = 52;
        const POINTS: usize = STEPS as usize + 1;
        let mut profile = [(0.0, 0.0); POINTS];
        for (i, sample) in (0..=STEPS).zip(&mut profile) {
            let u = f32::from(i) / f32::from(STEPS);
            let delay = match self.mode {
                Mode::Recording => (1.0 - u) * 0.3,
                Mode::Dictation => (u - 0.5).abs() * 0.54,
            };
            let energy = self.wave.trail_at(delay) * 0.51
                + self.wave.trail_at(delay + 0.055) * 0.29
                + self.wave.trail_at(delay + 0.132) * 0.2;
            let taper = (PI * u).sin().max(0.0).powf(1.28);
            *sample = (
                u,
                art::BAR_H * 0.5 * taper * (0.25 * self.strength + 0.71 * energy),
            );
        }
        let [base, body, tip, accent] = self.colors;
        let phase = self.phase();
        let pitch = 8.4 + 2.4 * (self.wave.live - self.wave.trail_at(0.12)).abs();
        for (layer, highlight) in [(0.0, accent), (1.0, tip), (2.0, body)] {
            let stops = [
                (0.0, base.faded(fade)),
                (0.35, body.faded(fade)),
                (0.62, highlight.faded(fade)),
                (1.0, accent.faded(fade)),
            ];
            let ink = Fill::Linear {
                from: (x, middle),
                to: (x + art::STRIP, middle),
                stops: &stops,
            };
            let mut front = [(0.0, 0.0); POINTS];
            let mut back = front;
            for ((a, b), &(u, amplitude)) in front.iter_mut().zip(&mut back).zip(&profile) {
                let angle = u * pitch
                    + phase * (0.73 + layer * 0.076)
                    + layer * 2.08
                    + 0.38 * (u * 2.0 * PI + self.wave.phase * 0.43 + layer).sin();
                let px = x + u * art::STRIP;
                *a = (
                    px,
                    middle + amplitude * (0.78 * angle.sin() + 0.19 * (angle * 1.63 + layer).cos()),
                );
                *b = (
                    px,
                    middle
                        + amplitude
                            * (0.68 * (angle + 1.4 + layer * 0.34).sin()
                                + 0.18 * (angle * 1.62 + layer).cos()),
                );
            }
            let mut band = [(0.0, 0.0); POINTS * 2];
            band[..POINTS].copy_from_slice(&front);
            back.reverse();
            band[POINTS..].copy_from_slice(&back);
            canvas.polygon(&band, &Fill::Solid(highlight.faded(0.21 * fade)));
            canvas.stroke(&back, 0.7, &Fill::Solid(body.faded(0.8 * fade)));
            canvas.stroke(&front, 1.0, &ink);
        }
    }
}

pub(super) fn module(
    canvas: &mut Canvas,
    text: &mut Text,
    theme: &Module,
    wave: &Wave,
    label: &str,
    top: f32,
) {
    let style = theme.measures.label(TAG);
    let spans = [(label, theme.state.live)];
    let (width, _) = text.measure(&spans, style, Layout::Line, canvas.scale_of());
    let gap = art::PART_GAP * theme.measures.spacing;
    let offset = art::DOT + gap + art::STRIP + gap;
    let left = SLOT.0 + (SLOT_W - offset - width) / 2.0;
    let middle = top + WAVE_H / 2.0;
    Aurora::new(wave, Mode::Recording, art::JADE_DARK).marks(canvas, (left, middle), gap);
    #[cfg(test)]
    Canvas::text_box(
        "module/label",
        (SLOT.0, SLOT.1, SLOT_W, super::view::SLOT_H),
    );
    text.draw(
        canvas,
        &spans,
        style,
        Layout::Line,
        (left + offset, middle - style.line_height / 2.0),
    );
}
