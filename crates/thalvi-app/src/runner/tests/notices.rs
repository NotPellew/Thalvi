//! Tests of the hold-key and overlay notices the runner shows and clears.

use std::sync::Arc;

use thalvi_desktop::config::DesktopConfig;
use thalvi_desktop::delivery::Delivery;
use thalvi_desktop::draft::Drafts;
use thalvi_desktop::history::Store as History;
use thalvi_desktop::host::HoldReport;
use tokio::sync::mpsc;
use tokio::task::LocalSet;

use super::*;
use crate::runner::requests::Requests;
use crate::runner::run::hold_failure;
use crate::status::{Failure, FailureKind, Mode, Status};

#[tokio::test]
async fn working_hold_keys_clear_the_shown_or_pending_failure_without_ending_a_capture() {
    let config = DesktopConfig::from_json_str("{}").unwrap();
    let (link, ends, _) = EngineLink::wire(&config, false);
    let publisher = ends.publisher;
    publisher.mode(Mode::Idle);
    let mut runner = Runner::new(
        config,
        Arc::new(Delivery::new(TestHost::default())),
        ends.control,
        Arc::clone(&publisher),
        ends.level,
        ends.audio,
        Shared {
            rig: NoticeRig,
            key: ends.key,
            quitting: ends.quitting,
            history: Arc::new(History::at("unused-history")),
            drafts: Arc::new(Drafts::default()),
            feeding: ends.feeding,
            paused: false,
            last_writing_window: ends.last_writing_window,
            learning: ends.learning,
            watch_enabled: ends.watch_enabled,
            learn_fields: ends.learn_fields,
            paste_keys: ends.paste_keys,
        },
    );
    for show in [true, false] {
        Box::pin(runner.handle(Control::HoldKeyFailed("Hyprland refused F9.".to_owned()))).await;
        if show {
            runner.open_microphone().await;
            runner.show_hold_problem();
            assert!(
                matches!(&publisher.view().mode, Mode::Failed(f) if f.headline == "Hold key unavailable")
            );
        }
        link.hold_problems()(HoldReport::Working);
        let control = runner.control.recv().await.unwrap();
        Box::pin(runner.handle(control)).await;
        assert!(
            runner.hold_problem.is_none(),
            "recovery clears a pending hold failure"
        );
        assert_eq!(
            publisher.view().mode,
            Mode::Idle,
            "recovery clears a shown hold failure"
        );
    }
    runner.hold_problem = Some("Hyprland refused F9.".to_owned());
    link.hold_problems()(HoldReport::Working);
    runner.open_microphone().await;
    assert!(
        runner.hold_problem.is_none(),
        "queued recovery clears the earlier pending failure"
    );

    let other = Mode::Failed(Failure {
        kind: FailureKind::Other,
        headline: "Another failure".to_owned(),
        notice: "Keep this.".to_owned(),
        causes: Vec::new(),
    });
    publisher.mode(other.clone());
    Box::pin(runner.handle(Control::HoldKeyFailed("Hyprland refused F9.".to_owned()))).await;
    runner.show_hold_problem();
    assert_eq!(
        publisher.view().mode,
        other,
        "a pending hold warning must wait while another failure is visible"
    );
    Box::pin(runner.handle(Control::HoldKeyWorks)).await;
    assert_eq!(
        publisher.view().mode,
        other,
        "unrelated failures stay visible"
    );

    let mut requests = Requests::default();
    assert!(!requests.take(Some(Control::HoldKeyFailed(
        "Hyprland refused F9.".to_owned()
    ))));
    assert!(
        !requests.take(Some(Control::HoldKeyWorks)),
        "recovery does not end the capture"
    );
    assert!(!requests.ended);
    assert_eq!(
        requests.hold_problem, None,
        "recovery clears a failure pending during capture"
    );
}

#[test]
fn a_refused_hold_key_is_kept_through_a_capture_and_told_in_plain_words() {
    let (sender, mut control) = mpsc::unbounded_channel();
    sender
        .send(Control::HoldKeyFailed(
            "Windows refused the hook.".to_owned(),
        ))
        .unwrap();
    let mut requests = Requests::default();
    assert!(
        !requests.read_queued(&mut control),
        "it does not end a capture"
    );
    assert_eq!(
        requests.hold_problem.as_deref(),
        Some("Windows refused the hook.")
    );
    let failure = hold_failure("Windows refused the hook.".to_owned());
    assert_eq!(
        (failure.notice.as_str(), failure.headline.as_str()),
        ("Windows refused the hook.", "Hold key unavailable")
    );
}

#[tokio::test(start_paused = true)]
async fn the_runner_reports_an_overlay_failure_and_clears_it_on_recovery() {
    let overlay_failure = || Failure {
        kind: FailureKind::Other,
        headline: "Status overlay unavailable".to_owned(),
        notice: "The overlay surface closed.".to_owned(),
        causes: Vec::new(),
    };
    LocalSet::new()
        .run_until(async {
            for (paused, resting) in [(false, Status::Listening), (true, Status::Paused)] {
                let script = FedRun::start(false, paused);
                yield_until("listening did not start", || {
                    *script.status.borrow() == resting
                })
                .await;
                script.link.send(Control::Overlay(Some(overlay_failure())));
                yield_until("the overlay failure was not reported", || {
                    matches!(
                        &*script.status.borrow(),
                        Status::Failed { notice, .. } if notice == "The overlay surface closed."
                    )
                })
                .await;
                script.link.send(Control::Overlay(None));
                yield_until("the overlay failure stayed after recovery", || {
                    *script.status.borrow() == resting
                })
                .await;
                script.stop().await;
            }
            let script = FedRun::start(false, false);
            yield_until("listening did not start", || {
                matches!(&*script.status.borrow(), Status::Listening)
            })
            .await;
            script
                .link
                .send(Control::HoldKeyFailed("Hold key refused.".to_owned()));
            yield_until("the hold-key failure was not reported", || {
                matches!(
                    &*script.status.borrow(),
                    Status::Failed { notice, .. } if notice == "Hold key refused."
                )
            })
            .await;
            script.link.send(Control::Overlay(Some(overlay_failure())));
            script.link.send(Control::Overlay(None));
            script.checkpoint().await;
            assert!(
                matches!(
                    &*script.status.borrow(),
                    Status::Failed { notice, .. } if notice == "Hold key refused."
                ),
                "overlay recovery must leave the unrelated failure visible"
            );
            script.link.send(Control::HoldKeyWorks);
            yield_until("the hold-key failure did not clear", || {
                matches!(&*script.status.borrow(), Status::Listening)
            })
            .await;
            script.stop().await;
        })
        .await;
}
