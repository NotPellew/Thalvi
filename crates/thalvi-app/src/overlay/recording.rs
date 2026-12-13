//! The recording light and rolling microphone history shared by all audio-only overlays.

use thalvi_desktop::theme::overlay::{Module, TAG, WAVE_H, neon as art};

use super::paint::{Canvas, Fill, Layout, Rgba, Text};
use super::view::{SLOT, SLOT_W, Wave};

pub(super) fn marks(
    canvas: &mut Canvas,
    wave: &Wave,
    red: Rgba,
    (left, middle): (f32, f32),
    gap: f32,
) {
    let ink = Fill::Solid(red);
    let radius = art::DOT / 2.0;
    canvas.rect((left, middle - radius, art::DOT, art::DOT), radius, &ink);
    let bar = 2.5;
    let newest = left + art::DOT + gap + art::STRIP - bar;
    for (age, level) in (0u8..13).zip(wave.history.iter().rev()) {
        let x = newest - f32::from(age) * 4.0;
        // The meter is already logarithmic. Leave room to see syllables in loud speech.
        let height = bar + (art::BAR_H - bar) * level.powi(3);
        canvas.rect((x, middle - height / 2.0, bar, height), bar / 2.0, &ink);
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
    marks(canvas, wave, theme.state.failed, (left, middle), gap);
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
