//! The list of recent dictations: a title and one line per dictation, inside the look's own panel.

use thalvi_desktop::theme::overlay::{CONFIRMATION, DRAFT, Measures, TARGET};

use super::paint::{Canvas, Fill, Layout, Rgba, Style, Text};
use crate::status::PickRow;

const TITLE: &str = "Paste a recent dictation";
const KEYS: &str = "↑↓  ⏎  Esc";

const PAD: f32 = 6.0;
const TITLE_H: f32 = 22.0;
const ROW_H: f32 = 20.0;
/// Between the text of a line and its age.
const GAP: f32 = 12.0;
/// The mark on the selected line, and the room every line leaves for it.
const MARK: (f32, f32) = (5.0, 13.0);

pub(super) struct Colors {
    pub(super) text: Rgba,
    pub(super) muted: Rgba,
    pub(super) accent: Rgba,
}

/// The height of the list with `rows` lines.
pub(super) fn height(rows: usize) -> f32 {
    #[expect(
        clippy::cast_precision_loss,
        reason = "the list holds at most eight lines"
    )]
    let rows = rows as f32;
    2.0 * PAD + TITLE_H + rows * ROW_H
}

/// Draws the list with its top-left corner at `(left, top)`, `width` points wide.
pub(super) fn draw(
    canvas: &mut Canvas,
    text: &mut Text,
    measures: Measures,
    colors: &Colors,
    (rows, selected): (&[PickRow], usize),
    (left, top, width): (f32, f32, f32),
) {
    let (title, body, side) = (
        measures.text(CONFIRMATION),
        measures.text(DRAFT),
        measures.text(TARGET),
    );
    let mut line = |canvas: &mut Canvas, y, height, indent, (words, style), color, note| {
        let right = put_right(
            canvas,
            text,
            (note, side, colors.muted),
            (left + width, y, height),
        );
        let start = left + indent;
        let room = right - GAP - start;
        #[cfg(test)]
        Canvas::text_box("list/line", (start, y, room, height));
        text.draw(
            canvas,
            &[(words, color)],
            style,
            Layout::Cut { width: room },
            (start, y + (height - style.line_height) / 2.0),
        );
    };
    line(
        canvas,
        top + PAD,
        TITLE_H,
        0.0,
        (TITLE, title),
        colors.muted,
        KEYS,
    );
    let mut y = top + PAD + TITLE_H;
    for (index, row) in rows.iter().enumerate() {
        if index == selected {
            mark(canvas, colors.accent, (left, y, width));
        }
        line(
            canvas,
            y,
            ROW_H,
            MARK.1,
            (&row.text, body),
            colors.text,
            &row.age,
        );
        y += ROW_H;
    }
}

/// Draws one word against the right edge; where it starts.
fn put_right(
    canvas: &mut Canvas,
    text: &mut Text,
    (word, style, color): (&str, Style, Rgba),
    (right, y, height): (f32, f32, f32),
) -> f32 {
    let spans = [(word, color)];
    let (width, _) = text.measure(&spans, style, Layout::Line, canvas.scale_of());
    let left = right - width;
    #[cfg(test)]
    Canvas::text_box("list/note", (left - 1.0, y, width + 2.0, height));
    text.draw(
        canvas,
        &spans,
        style,
        Layout::Line,
        (left, y + (height - style.line_height) / 2.0),
    );
    left
}

/// The tint and the pointer of the selected line.
fn mark(canvas: &mut Canvas, accent: Rgba, (left, y, width): (f32, f32, f32)) {
    canvas.rect(
        (left - 4.0, y, width + 8.0, ROW_H),
        3.0,
        &Fill::Solid(accent.faded(0.18)),
    );
    let (size, _) = MARK;
    let middle = y + ROW_H / 2.0;
    canvas.polygon(
        &[
            (left, middle - size),
            (left + size + 2.0, middle),
            (left, middle + size),
        ],
        &Fill::Solid(accent),
    );
}
