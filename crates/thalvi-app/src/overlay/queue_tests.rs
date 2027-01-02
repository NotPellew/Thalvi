//! What becomes of the messages the overlay is told while no thread reads them.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use thalvi_desktop::config::Look;
use thalvi_desktop::theme::Style;

use super::{Message, Overlay, Overlaying, Visibility, Wanted};
use crate::status::Status;

fn capturing() -> Status {
    Status::Capturing {
        target: None,
        committed: "hello".to_owned(),
        partial: None,
        notice: None,
    }
}

#[test]
fn what_the_overlay_is_told_before_its_thread_starts_waits_for_it_in_order() {
    let overlay = Overlay::default();
    overlay.show_draft(false);
    overlay.set_style(Arc::new(Style::of(Look::Neon)));
    overlay.set_dark(false);
    overlay.show(&capturing());
    overlay.apply(Visibility::Hide);
    overlay.level(0.25);
    let waiting = overlay.waiting.lock().unwrap().take().unwrap();
    let start = Instant::now();
    let mut thread = Overlaying::new(false, start);
    let mut taken = 0;
    for message in waiting.try_iter() {
        thread.take(message, start);
        taken += 1;
    }
    assert_eq!(taken, 5);
    assert!(!thread.view.show_draft);
    assert_eq!(*thread.style, Style::of(Look::Neon));
    assert!(!thread.dark);
    assert!(matches!(thread.view.status, Status::Capturing { .. }));
    assert_eq!(thread.wanted, Wanted::Hidden, "the later hide wins");
    assert!((f32::from_bits(overlay.level.load(Ordering::Relaxed)) - 0.25).abs() < f32::EPSILON);
}

#[test]
fn an_overlay_that_stays_off_keeps_nothing_it_is_told() {
    let overlay = Overlay::default();
    overlay.show(&capturing());
    overlay.stay_off();
    overlay.show(&capturing());
    assert!(
        overlay.messages.send(Message::Draft(true)).is_err(),
        "nothing holds the queue any more"
    );
}
