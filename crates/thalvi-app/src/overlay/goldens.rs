//! Compares whole overlay frames with the reference images in `tests/goldens`, drawn on Linux.
//! `THALVI_UPDATE_GOLDENS=1` rewrites the references that no longer match.

use std::fs;
use std::path::Path;
use std::sync::Arc;

use thalvi_desktop::capture::CaptureRoute;
use thalvi_desktop::config::Look;
use thalvi_desktop::theme::Style;
use tiny_skia::{IntSize, Pixmap};

use super::paint::Text;
use super::painter::Painter;
use super::view::View;
use crate::status::{FailureKind, Status};

/// How far a premultiplied channel may be from the reference.
const TOLERANCE: u8 = 12;

/// When each status arrives on the overlay's clock: Holo's shine is passing and the caret is on.
const SHOWN_AT: f64 = 5.0;

const LOOKS: [(&str, Look, bool); 6] = [
    ("plain-dark", Look::Plain, true),
    ("plain-light", Look::Plain, false),
    ("neon-dark", Look::Neon, true),
    ("neon-light", Look::Neon, false),
    ("holo-dark", Look::Holo, true),
    ("gunmetal-dark", Look::Gunmetal, true),
];

fn states() -> [(&'static str, Status); 8] {
    let target = || Some("kitty".to_owned());
    [
        ("paused", Status::Paused),
        ("listening", Status::Listening),
        (
            "capturing",
            Status::Capturing {
                target: target(),
                committed: "Move the meeting to Friday".to_owned(),
                partial: Some("and tell Sam".to_owned()),
                notice: None,
            },
        ),
        (
            "pending",
            Status::Pending {
                target: target(),
                route: CaptureRoute::Paste,
                text: "Move the meeting to Friday.".to_owned(),
                waiting_for_quiet: false,
                pause_ms: 1000,
                copies: false,
                final_confirmation: None,
            },
        ),
        (
            "finishing",
            Status::Finishing {
                target: target(),
                route: CaptureRoute::Write,
            },
        ),
        (
            "writing",
            Status::Writing {
                target: target(),
                text: "Move the meeting to Friday.".to_owned(),
            },
        ),
        (
            "done",
            Status::Done {
                target: target(),
                route: CaptureRoute::Paste,
                notice: "Delivered.".to_owned(),
                wake_words: true,
            },
        ),
        (
            "failed",
            Status::Failed {
                kind: FailureKind::Other,
                offer: None,
                notice: "The microphone sent no words.".to_owned(),
                headline: "No words heard".to_owned(),
                causes: Vec::new(),
            },
        ),
    ]
}

/// The frame 0.4 s after `status` arrived, with the voice at a steady level.
fn render(look: Look, dark: bool, status: &Status) -> Pixmap {
    let mut view = View::new(true);
    view.set_status(status.clone(), SHOWN_AT);
    for step in 0..=25 {
        view.poll(SHOWN_AT + f64::from(step) * 0.016, 0.6);
    }
    let style = Arc::new(Style::of(look));
    let mut painter = Painter::with_text(Text::bundled(), 1.0, style, dark).unwrap();
    let frame = painter.draw(&view, view.clock);
    let rgba = frame
        .bgra
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|&[b, g, r, a]| [r, g, b, a])
        .collect();
    Pixmap::from_vec(rgba, IntSize::from_wh(frame.width, frame.height).unwrap()).unwrap()
}

/// What sets `frame` apart from the image at `reference`, or `None` when they match.
fn mismatch(frame: &Pixmap, reference: &Path) -> Option<String> {
    let reference = match Pixmap::load_png(reference) {
        Ok(reference) => reference,
        Err(error) => return Some(format!("the reference cannot be read: {error}")),
    };
    let size = |image: &Pixmap| (image.width(), image.height());
    if size(frame) != size(&reference) {
        return Some(format!(
            "the size is {:?}, not {:?}",
            size(frame),
            size(&reference)
        ));
    }
    let off: Vec<u8> = frame
        .data()
        .as_chunks::<4>()
        .0
        .iter()
        .zip(reference.data().as_chunks::<4>().0)
        .filter_map(|(got, want)| got.iter().zip(want).map(|(a, b)| a.abs_diff(*b)).max())
        .filter(|difference| *difference > TOLERANCE)
        .collect();
    let max = off.iter().max()?;
    Some(format!("{} pixels differ (max {max})", off.len()))
}

#[test]
fn overlay_goldens() {
    let app = Path::new(env!("CARGO_MANIFEST_DIR"));
    let references = app.join("tests/goldens");
    let actual = app.join("../../target/overlay-goldens/actual");
    let update = std::env::var_os("THALVI_UPDATE_GOLDENS").is_some_and(|value| value == "1");
    // An earlier run's frames would pass for this run's.
    let _ = fs::remove_dir_all(&actual);
    let mut failures = Vec::new();
    for (look_name, look, dark) in LOOKS {
        for (state, status) in states() {
            let name = format!("{look_name}-{state}.png");
            let frame = render(look, dark, &status);
            assert!(
                frame == render(look, dark, &status),
                "{name}: drawing it twice gave two different frames"
            );
            let reference = references.join(&name);
            let Some(difference) = mismatch(&frame, &reference) else {
                continue;
            };
            if update {
                frame.save_png(&reference).unwrap();
            } else {
                fs::create_dir_all(&actual).unwrap();
                frame.save_png(actual.join(&name)).unwrap();
                failures.push(format!("  {name}: {difference}"));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "overlay frames differ from crates/thalvi-app/tests/goldens; see target/overlay-goldens/actual/\n{}\n\
         If the change is intended, run THALVI_UPDATE_GOLDENS=1 cargo test -p thalvi-app overlay_goldens \
         and commit the images.",
        failures.join("\n")
    );
}
