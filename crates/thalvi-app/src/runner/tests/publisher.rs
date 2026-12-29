//! Tests of the status the runner publishes and of the app's handle stopping it.

use std::sync::mpsc as std_mpsc;
use std::time::Duration;

use thalvi_desktop::capture::{CaptureRoute, EndingPauses};
use thalvi_desktop::engine::EngineState;
use thalvi_desktop::hold::Refusal;
use tokio::sync::watch;

use super::*;
use crate::announcement::tests::Spoken;
use crate::status::{Mode, Status};

#[test]
fn stopped_is_not_reported_until_background_writes_finish() {
    let (link, mut ends, stopped) = EngineLink::wire(&feed_config(), false);
    let (writing, started) = std_mpsc::channel();
    let (release, pending) = std_mpsc::channel();
    let (quitting, quit) = std_mpsc::channel();
    let (returned, status) = std_mpsc::channel();
    let closing = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        drop(runtime.spawn_blocking(move || {
            writing.send(()).unwrap();
            pending.recv_timeout(Duration::from_secs(5)).unwrap();
        }));
        finish_runtime(runtime, &stopped);
    });
    started.recv_timeout(Duration::from_secs(5)).unwrap();
    let caller = std::thread::spawn(move || {
        quitting.send(()).unwrap();
        link.quit();
        returned.send(()).unwrap();
    });
    quit.recv_timeout(Duration::from_secs(5)).unwrap();
    let premature = status.recv_timeout(Duration::from_millis(100));
    release.send(()).unwrap();
    closing.join().unwrap();
    caller.join().unwrap();
    assert!(matches!(ends.control.try_recv(), Ok(Control::Quit)));
    assert!(
        matches!(premature, Err(std_mpsc::RecvTimeoutError::Timeout)),
        "quit acknowledged a pending write"
    );
    status.recv_timeout(Duration::from_secs(5)).unwrap();
}

#[test]
fn a_refused_press_tells_followers_even_when_the_failure_is_already_the_status() {
    let (out, mut status) = watch::channel(Status::Paused);
    let publisher = Publisher::new(out, EndingPauses::default());
    let cases = [
        (Refusal::MicrophoneClosed, "Microphone closed — key ignored"),
        (Refusal::Paused, "Paused — key ignored"),
        (Refusal::Paused, "Paused — key ignored"),
        (Refusal::MicrophoneClosed, "Paused — key ignored"),
    ];
    for (refusal, headline) in cases {
        status.borrow_and_update();
        publisher.refused(refusal);
        assert!(status.has_changed().unwrap(), "{refusal:?}");
        assert!(
            matches!(&*status.borrow(), Status::Failed { headline: shown, .. } if *shown == headline),
            "{refusal:?}"
        );
    }
}

#[test]
fn a_queued_rebuild_is_published_while_the_capture_keeps_its_status() {
    let (out, status) = watch::channel(Status::Paused);
    let publisher = Publisher::new(out, EndingPauses::default());
    let mut queued = publisher.rebuilding.subscribe();
    publisher.mode(Mode::Idle);
    publisher.update(|view| {
        view.engine = EngineState::Capturing {
            committed: "keep speaking".to_owned(),
            partial: None,
            notice: None,
        };
    });
    assert!(!*queued.borrow());
    assert!(!queued.has_changed().unwrap(), "no rebuild was queued");

    publisher.queue_rebuild();
    assert!(queued.has_changed().unwrap(), "the rebuild was queued");
    assert!(
        *queued.borrow_and_update(),
        "the next dictation waits for the rebuild"
    );
    assert!(
        matches!(&*status.borrow(), Status::Capturing { .. }),
        "the running capture is not loading"
    );

    let seq = publisher.start_apply();
    publisher.set_applying(true);
    assert!(
        !queued.has_changed().unwrap(),
        "the rebuild is still pending"
    );

    publisher.finish_apply(seq);
    assert!(queued.has_changed().unwrap(), "the rebuild finished");
    assert!(!*queued.borrow(), "the rebuild is done");
}

#[test]
fn a_desktop_that_only_copies_names_no_window_and_labels_the_countdown_a_copy() {
    for (copies, target) in [(true, None), (false, Some("kitty"))] {
        let (out, status) = watch::channel(Status::Paused);
        let publisher = Publisher::new(out, EndingPauses::default());
        publisher.mode(Mode::Idle);
        publisher.update(|view| {
            view.engine = EngineState::PendingEnding {
                route: CaptureRoute::Submit,
                text: "hi".to_owned(),
                waiting_for_quiet: false,
                preview: None,
            };
        });
        publisher.woke(Some("kitty".to_owned()), copies);
        assert!(
            matches!(
                &*status.borrow(),
                Status::Pending { target: shown, copies: counted, .. }
                    if shown.as_deref() == target && *counted == copies
            ),
            "{copies}: {:?}",
            *status.borrow()
        );
    }
}

#[test]
fn a_new_capture_does_not_announce_where_the_last_words_went_again() {
    for in_window in [true, false] {
        let spoken = Spoken::default();
        let (out, _status) = watch::channel(Status::Listening);
        let publisher =
            Publisher::announcing(out, EndingPauses::default(), Some(Arc::new(spoken.clone())));
        publisher.woke(Some("Editor".to_owned()), false);
        publisher.mode(Mode::Done {
            route: CaptureRoute::Paste,
            notice: "Delivered.".to_owned(),
            in_window,
        });
        let said = spoken.said();
        assert_eq!(said.len(), 1, "{said:?}");

        publisher.woke(Some("kitty".to_owned()), false);
        for engine in [EngineState::StartingCapture, EngineState::Listening] {
            publisher.update(|view| view.engine = engine);
        }
        assert_eq!(spoken.said(), said, "in_window: {in_window}");
    }
}
