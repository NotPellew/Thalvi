//! Tests of the hold-key and overlay notices the runner shows and clears.

use std::sync::Arc;
use std::time::Duration;

use thalvi_desktop::config::DesktopConfig;
use thalvi_desktop::delivery::Delivery;
use thalvi_desktop::draft::Drafts;
use thalvi_desktop::history::Store as History;
use thalvi_desktop::host::{HoldReport, HoldWatch};
use tokio::sync::mpsc;
use tokio::task::LocalSet;

use super::microphone::press_audio;
use super::*;
use crate::key_watch::replace_command;
use crate::runner::requests::Requests;
use crate::runner::run::hold_failure;
use crate::status::{Failure, FailureKind, Mode, Status};

/// A runner that is idle and has loaded no engine, with the app's link to it.
fn notice_runner() -> (EngineLink, Arc<Publisher>, Runner<NoticeRig>) {
    let config = DesktopConfig::from_json_str("{}").unwrap();
    let (link, ends, _) = EngineLink::wire(&config, false);
    let publisher = ends.publisher;
    publisher.mode(Mode::Idle);
    let runner = Runner::new(
        config,
        Arc::new(Delivery::new(TestHost::default())),
        ends.control,
        Arc::clone(&publisher),
        ends.level,
        ends.audio,
        Shared {
            rig: NoticeRig,
            key: ends.key,
            screen: ends.screen,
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
    (link, publisher, runner)
}

#[tokio::test]
async fn working_hold_keys_clear_the_shown_or_pending_failure_without_ending_a_capture() {
    let (link, publisher, mut runner) = notice_runner();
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

#[tokio::test]
async fn control_key_and_hold_key_problems_clear_only_their_own() {
    let (_link, publisher, mut runner) = notice_runner();

    // The Control key is refused; the hold keys recover. The Control key's notice stays.
    Box::pin(runner.handle(Control::CommandKeyFailed("F11 is taken.".to_owned()))).await;
    Box::pin(runner.handle(Control::HoldKeyWorks)).await;
    assert_eq!(
        runner.command_problem.as_deref(),
        Some("F11 is taken."),
        "hold keys recovering does not clear the Control key's notice"
    );
    assert!(runner.hold_problem.is_none());

    // The Control key recovers; its notice goes.
    Box::pin(runner.handle(Control::CommandKeyWorks)).await;
    assert!(runner.command_problem.is_none());

    // The reverse: a hold key problem is not cleared by the Control key recovering.
    Box::pin(runner.handle(Control::HoldKeyFailed("F9 is taken.".to_owned()))).await;
    Box::pin(runner.handle(Control::CommandKeyWorks)).await;
    assert_eq!(
        runner.hold_problem.as_deref(),
        Some("F9 is taken."),
        "Control key recovering does not clear the hold keys' notice"
    );
    assert!(runner.command_problem.is_none());

    // Each shown failure is cleared only by its own recovery.
    runner.show_hold_problem();
    assert!(
        matches!(&publisher.view().mode, Mode::Failed(f) if f.headline == "Hold key unavailable")
    );
    Box::pin(runner.handle(Control::CommandKeyWorks)).await;
    assert!(
        matches!(&publisher.view().mode, Mode::Failed(f) if f.headline == "Hold key unavailable"),
        "Control key recovery leaves the hold key failure shown"
    );
    Box::pin(runner.handle(Control::HoldKeyWorks)).await;
    assert_eq!(publisher.view().mode, Mode::Idle);

    Box::pin(runner.handle(Control::CommandKeyFailed("F11 is taken.".to_owned()))).await;
    runner.open_microphone().await;
    runner.show_hold_problem();
    assert!(
        matches!(&publisher.view().mode, Mode::Failed(f) if f.headline == "Control key unavailable")
    );
    Box::pin(runner.handle(Control::HoldKeyWorks)).await;
    assert!(
        matches!(&publisher.view().mode, Mode::Failed(f) if f.headline == "Control key unavailable"),
        "hold key recovery leaves the Control key failure shown"
    );
    Box::pin(runner.handle(Control::CommandKeyWorks)).await;
    assert_eq!(publisher.view().mode, Mode::Idle);
}

#[tokio::test]
async fn key_problem_rows_keep_their_own_and_show_both() {
    enum Shown {
        Hold(&'static str),
        Command(&'static str),
        Both(&'static str, &'static str),
    }
    let cases = [
        (
            "hold keys fail then Control works",
            vec![
                Control::HoldKeyFailed("Hyprland refused F9.".to_owned()),
                Control::CommandKeyWorks,
            ],
            Shown::Hold("Hyprland refused F9."),
        ),
        (
            "Control fails then hold keys work",
            vec![
                Control::CommandKeyFailed("Hyprland refused F11.".to_owned()),
                Control::HoldKeyWorks,
            ],
            Shown::Command("Hyprland refused F11."),
        ),
        (
            "both fail",
            vec![
                Control::HoldKeyFailed("Hyprland refused F9.".to_owned()),
                Control::CommandKeyFailed("Hyprland refused F11.".to_owned()),
            ],
            Shown::Both("Hyprland refused F9.", "Hyprland refused F11."),
        ),
        (
            "both fail, Control first",
            vec![
                Control::CommandKeyFailed("Hyprland refused F11.".to_owned()),
                Control::HoldKeyFailed("Hyprland refused F9.".to_owned()),
            ],
            Shown::Both("Hyprland refused F9.", "Hyprland refused F11."),
        ),
        (
            "both fail then hold notice refreshes",
            vec![
                Control::HoldKeyFailed("Hyprland refused F9.".to_owned()),
                Control::CommandKeyFailed("Hyprland refused F11.".to_owned()),
                Control::HoldKeyFailed("Hyprland refused F8.".to_owned()),
            ],
            Shown::Both("Hyprland refused F8.", "Hyprland refused F11."),
        ),
    ];
    for (name, controls, shown) in cases {
        let (_link, publisher, mut runner) = notice_runner();
        for control in controls {
            Box::pin(runner.handle(control)).await;
            runner.show_hold_problem();
        }
        let Mode::Failed(failure) = &publisher.view().mode else {
            panic!("{name}: no failure shown");
        };
        match shown {
            Shown::Hold(notice) => {
                assert_eq!(failure.headline, "Hold key unavailable", "{name}");
                assert_eq!(failure.notice, notice, "{name}");
            }
            Shown::Command(notice) => {
                assert_eq!(failure.headline, "Control key unavailable", "{name}");
                assert_eq!(failure.notice, notice, "{name}");
            }
            Shown::Both(hold, command) => {
                assert_eq!(
                    failure.headline, "Hold keys and Control key unavailable",
                    "{name}"
                );
                assert!(
                    failure.notice.contains(hold) && failure.notice.contains(command),
                    "{name}: both notices are shown: {}",
                    failure.notice
                );
            }
        }
    }
}

#[tokio::test]
async fn both_key_problems_clear_one_at_a_time_in_either_order() {
    for hold_first in [true, false] {
        let (_link, publisher, mut runner) = notice_runner();
        Box::pin(runner.handle(Control::HoldKeyFailed("F9 is taken.".to_owned()))).await;
        Box::pin(runner.handle(Control::CommandKeyFailed("F11 is taken.".to_owned()))).await;
        runner.show_hold_problem();
        assert!(
            matches!(
                &publisher.view().mode,
                Mode::Failed(f) if f.headline == "Hold keys and Control key unavailable"
            ),
            "hold_first={hold_first}"
        );
        let (first, second, remaining) = if hold_first {
            (
                Control::HoldKeyWorks,
                Control::CommandKeyWorks,
                ("Control key unavailable", "F11 is taken."),
            )
        } else {
            (
                Control::CommandKeyWorks,
                Control::HoldKeyWorks,
                ("Hold key unavailable", "F9 is taken."),
            )
        };
        Box::pin(runner.handle(first)).await;
        assert!(
            matches!(
                &publisher.view().mode,
                Mode::Failed(f) if f.headline == remaining.0 && f.notice == remaining.1
            ),
            "hold_first={hold_first}: {:?}",
            publisher.view().mode
        );
        Box::pin(runner.handle(second)).await;
        assert_eq!(publisher.view().mode, Mode::Idle, "hold_first={hold_first}");
    }
}

/// Reports a problem when it is dropped, as a watch does that cannot remove its bind.
struct Stuck<F: Fn(HoldReport)>(F);

impl<F: Fn(HoldReport)> Drop for Stuck<F> {
    fn drop(&mut self) {
        (self.0)(HoldReport::Problem("F11 stays bound.".to_owned()));
    }
}

#[tokio::test]
async fn an_accepted_control_key_change_clears_the_old_keys_problem_but_not_a_new_one() {
    let (link, publisher, mut runner) = notice_runner();
    for shown in [true, false] {
        for enabled in [true, false] {
            let mut watch = Some(HoldWatch::new(()));
            Box::pin(runner.handle(Control::CommandKeyFailed("F11 is taken.".to_owned()))).await;
            if shown {
                runner.show_hold_problem();
                assert!(publisher.failed_with("Control key unavailable"));
            }
            let next = enabled.then(|| HoldWatch::new(()));
            replace_command(&mut watch, next, &link, enabled);
            let control = runner.control.try_recv().unwrap();
            Box::pin(runner.handle(control)).await;
            let case = format!("shown {shown}, desktop control {enabled}");
            assert_eq!(watch.is_some(), enabled, "{case}");
            assert_eq!(runner.command_problem, None, "{case}");
            assert_eq!(publisher.view().mode, Mode::Idle, "{case}");
        }
    }

    let mut watch = Some(HoldWatch::new(Stuck(link.command_problems())));
    replace_command(&mut watch, None, &link, false);
    while let Ok(control) = runner.control.try_recv() {
        Box::pin(runner.handle(control)).await;
    }
    assert_eq!(runner.command_problem.as_deref(), Some("F11 stays bound."));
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
async fn an_idle_tap_is_told_once_and_leaves_the_next_wake_capture_alone() {
    use thalvi_desktop::capture::CaptureRoute;
    use thalvi_desktop::frame::FRAME_SAMPLES;
    use thalvi_desktop::hold::Refusal;
    use thalvi_desktop::recognizer::RecognizerEvent;
    use thalvi_desktop::wake::WakeEvent;

    LocalSet::new()
        .run_until(async {
            for cancelled in [false, true] {
                let label = if cancelled { "cancelled" } else { "delivered" };
                let mut script = FedRun::start(false, false);
                yield_until("listening did not start", || {
                    matches!(&*script.status.borrow(), Status::Listening)
                })
                .await;
                let key = script.link.hold_input();
                key.set(true);
                key.set(false);
                status_until(
                    &mut script.status,
                    "the idle tap was not reported",
                    |status| {
                        matches!(
                            status,
                            Status::Failed { notice, headline, .. }
                                if notice == Refusal::TooQuick.notice()
                                    && headline == Refusal::TooQuick.headline()
                        )
                    },
                )
                .await;
                tokio::time::advance(Duration::from_secs(1)).await;

                script.server.ready();
                script.wake.fire(WakeEvent::Capture);
                let mut heard = [0_i16; FRAME_SAMPLES];
                heard[1] = 1_500;
                script.send_frame(&heard);
                status_until(
                    &mut script.status,
                    "the wake dictation did not start",
                    |status| matches!(status, Status::Capturing { .. }),
                )
                .await;
                if cancelled {
                    script.link.send(Control::Cancel);
                    status_until(
                        &mut script.status,
                        "the cancelled capture turned into a failure",
                        |status| matches!(status, Status::Listening),
                    )
                    .await;
                    assert_eq!(script.pasted(), Vec::<String>::new(), "{label}");
                } else {
                    script
                        .server
                        .emit(Ok(RecognizerEvent::Final("Hello paste that".to_owned())));
                    pump_until("the dictation was not pasted", || {
                        script.pasted() == ["Hello"]
                    })
                    .await;
                    status_until(
                        &mut script.status,
                        "the dictation result was not shown",
                        |status| {
                            matches!(
                                status,
                                Status::Done {
                                    route: CaptureRoute::Paste,
                                    ..
                                }
                            )
                        },
                    )
                    .await;
                    assert!(
                        matches!(
                            &*script.status.borrow(),
                            Status::Done { route: CaptureRoute::Paste, notice, .. }
                                if notice == "Delivered."
                        ),
                        "{label}: the earlier tap leaked into the dictation: {:?}",
                        script.status.borrow()
                    );
                }
                script.stop().await;
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_final_cut_short_by_the_speech_server_says_so_in_the_done_notice() {
    use thalvi_desktop::capture::CaptureRoute;
    use thalvi_desktop::frame::FRAME_SAMPLES;
    use thalvi_desktop::recognizer::RecognizerEvent;
    use thalvi_desktop::wake::WakeEvent;

    LocalSet::new()
        .run_until(async {
            for (cut_short, expected) in [
                (
                    true,
                    "Delivered. Cut short: the recognizer repeated itself.",
                ),
                (false, "Delivered."),
            ] {
                let mut script = FedRun::start(false, false);
                yield_until("listening did not start", || {
                    matches!(&*script.status.borrow(), Status::Listening)
                })
                .await;
                script.server.ready();
                script.server.length_stop(cut_short);
                script.wake.fire(WakeEvent::Capture);
                let mut heard = [0_i16; FRAME_SAMPLES];
                heard[1] = 1_500;
                script.send_frame(&heard);
                status_until(
                    &mut script.status,
                    "the wake dictation did not start",
                    |status| matches!(status, Status::Capturing { .. }),
                )
                .await;
                script
                    .server
                    .emit(Ok(RecognizerEvent::Final("Hello paste that".to_owned())));
                pump_until("the dictation was not pasted", || {
                    script.pasted() == ["Hello"]
                })
                .await;
                status_until(
                    &mut script.status,
                    "the dictation result was not shown",
                    |status| {
                        matches!(
                            status,
                            Status::Done {
                                route: CaptureRoute::Paste,
                                notice,
                                ..
                            } if notice == expected
                        )
                    },
                )
                .await;
                script.stop().await;
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_cut_short_final_after_the_microphone_fails_marks_the_notice_and_history() {
    use thalvi_desktop::audio::AudioError;
    use thalvi_desktop::history::Outcome;
    use thalvi_desktop::recognizer::RecognizerEvent;
    use thalvi_desktop::wake::WakeEvent;

    LocalSet::new()
        .run_until(async {
            let dir = std::env::temp_dir().join(format!(
                "thalvi-notice-cut-short-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            let history = Arc::new(History::at(dir.join("history.json")));
            let config = DesktopConfig::from_json_str(
                r#"{"ending_pause":{"paste":0},"history":{"enabled":true}}"#,
            )
            .unwrap();
            let mut script = FedRun::configured(
                false,
                false,
                FedOptions {
                    config,
                    history: Arc::clone(&history),
                    ..Default::default()
                },
            );
            yield_until("listening did not start", || {
                matches!(&*script.status.borrow(), Status::Listening)
            })
            .await;
            script.server.ready();
            script.server.buffer_audio();
            script.server.length_stop(true);
            script.wake.fire(WakeEvent::Capture);
            let voice = super::fed::spoken_clip().into_frames();
            script.send_frame(&voice[0]);
            status_until(
                &mut script.status,
                "the wake dictation did not start",
                |status| matches!(status, Status::Capturing { .. }),
            )
            .await;
            for frame in &voice[..3] {
                script.send_frame(frame);
            }
            for _ in 0..4 {
                tokio::task::yield_now().await;
            }
            script.fail_microphone(AudioError::DeviceLost);
            for _ in 0..4 {
                tokio::task::yield_now().await;
            }
            script
                .server
                .emit(Ok(RecognizerEvent::Final("Third line cut.".to_owned())));
            let expected = "The microphone was disconnected. What you said so far is on the clipboard. Cut short: the recognizer repeated itself.";
            status_until(
                &mut script.status,
                "the interrupted dictation did not show the cut-short failure",
                |status| matches!(status, Status::Failed { notice, .. } if notice == expected),
            )
            .await;
            let entries = tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    let entries = history.list().unwrap();
                    if !entries.is_empty() {
                        return entries;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("the interrupted dictation was not kept in history");
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].text, "Third line cut.");
            assert_eq!(entries[0].outcome, Outcome::Failed);
            assert!(entries[0].length_stop);
            script.stop().await;
            let _ = std::fs::remove_dir_all(&dir);
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_press_right_after_a_tap_dictates_and_is_not_refused() {
    use thalvi_desktop::recognizer::RecognizerEvent;

    LocalSet::new()
        .run_until(async {
            // How long after the tap's release the key goes down again.
            for gap in [0, 20, 80] {
                let mut script = FedRun::start(false, false);
                yield_until("listening did not start", || {
                    matches!(&*script.status.borrow(), Status::Listening)
                })
                .await;
                let key = script.link.hold_input();
                key.set(true);
                status_until(&mut script.status, "the tap did not start", |status| {
                    matches!(status, Status::Starting { .. })
                })
                .await;
                key.set(false);
                if gap > 0 {
                    status_until(&mut script.status, "the tap was not told", |status| {
                        matches!(status, Status::Failed { headline, .. }
                            if headline == "Key released too soon")
                    })
                    .await;
                    tokio::time::sleep(Duration::from_millis(gap)).await;
                }
                script.server.connect_again();
                script.server.ready();
                key.set(true);
                status_until(
                    &mut script.status,
                    "the press after the tap started nothing",
                    |status| matches!(status, Status::Capturing { .. }),
                )
                .await;
                tokio::time::sleep(Duration::from_millis(400)).await;
                script
                    .server
                    .emit(Ok(RecognizerEvent::Final("Hello".to_owned())));
                tokio::time::sleep(Duration::from_millis(20)).await;
                key.set(false);
                pump_until("the dictation was not pasted", || {
                    script.pasted() == ["Hello"]
                })
                .await;
                status_until(&mut script.status, "the paste was not told", |status| {
                    matches!(status, Status::Done { notice, .. } if notice == "Delivered.")
                })
                .await;
                script.stop().await;
            }
        })
        .await;
}

fn overlay_failure() -> Failure {
    Failure {
        kind: FailureKind::Other,
        headline: "Status overlay unavailable".to_owned(),
        notice: "The overlay surface closed.".to_owned(),
        causes: Vec::new(),
    }
}

fn shown_headline(status: &Status) -> Option<&str> {
    match status {
        Status::Failed { headline, .. } => Some(headline),
        _ => None,
    }
}

/// Waits until the runner has shown what it kept: the first answer can come while the microphone
/// still opens or the capture still ends.
async fn settled(script: &FedRun) {
    script.checkpoint().await;
    script.checkpoint().await;
}

/// Starts a dictation by wake word and cancels it.
async fn cancelled_capture(script: &mut FedRun, during: Vec<Control>) {
    use thalvi_desktop::frame::FRAME_SAMPLES;
    use thalvi_desktop::wake::WakeEvent;

    script.wake.fire(WakeEvent::Capture);
    let mut heard = [0_i16; FRAME_SAMPLES];
    heard[1] = 1_500;
    script.send_frame(&heard);
    status_until(
        &mut script.status,
        "the dictation did not start",
        |status| matches!(status, Status::Starting { .. } | Status::Capturing { .. }),
    )
    .await;
    for control in during {
        script.link.send(control);
    }
    script.link.send(Control::Cancel);
}

#[tokio::test(start_paused = true)]
async fn a_failure_reported_at_startup_or_during_a_capture_is_shown_afterwards() {
    const OVERLAY: &str = "Status overlay unavailable";
    const SWITCH: &str = "Could not switch model";
    let overlay = || Control::Overlay(Some(overlay_failure()));
    let switch = || Control::OfferFailed("The download failed.".to_owned());
    let settings = || Control::Apply(Box::new(feed_config()));
    let cases = || {
        [
            (vec![overlay()], Some(OVERLAY)),
            (vec![switch()], Some(SWITCH)),
            (vec![switch(), overlay()], Some(OVERLAY)),
            (vec![overlay(), settings()], Some(OVERLAY)),
            (vec![overlay(), Control::Overlay(None)], None),
            (vec![switch(), Control::Overlay(None)], Some(SWITCH)),
        ]
    };
    LocalSet::new()
        .run_until(async {
            for capturing in [false, true] {
                for (case, (reported, expected)) in cases().into_iter().enumerate() {
                    let mut script = FedRun::start(false, false);
                    if capturing {
                        yield_until("listening did not start", || {
                            matches!(&*script.status.borrow(), Status::Listening)
                        })
                        .await;
                        cancelled_capture(&mut script, reported).await;
                    } else {
                        for control in reported {
                            script.link.send(control);
                        }
                    }
                    settled(&script).await;
                    assert_eq!(
                        shown_headline(&script.status.borrow()),
                        expected,
                        "case {case}, capturing={capturing}"
                    );
                    script.stop().await;
                }
            }
        })
        .await;
}

#[derive(Clone, Copy, Debug)]
enum Route {
    Wake,
    Audio,
    Command,
}

#[tokio::test(start_paused = true)]
async fn a_control_key_press_at_startup_is_refused_before_a_waiting_overlay_failure_shows() {
    LocalSet::new()
        .run_until(async {
            let closed = "Microphone closed — key ignored";
            for (paused, settings, refusal, next) in [
                (false, false, closed, Some(Route::Wake)),
                (false, false, closed, Some(Route::Audio)),
                (false, false, closed, Some(Route::Command)),
                (false, true, closed, None),
                (true, false, "Paused — key ignored", None),
            ] {
                let label = format!("paused={paused} settings={settings} next={next:?}");
                let mut script = FedRun::start(false, paused);
                script.link.command.enable(true);
                script.link.send(Control::Overlay(Some(overlay_failure())));
                script.link.command.press().unwrap();
                if settings {
                    script.link.send(Control::Apply(Box::new(feed_config())));
                }
                settled(&script).await;
                assert_eq!(
                    shown_headline(&script.status.borrow()),
                    Some(refusal),
                    "{label}"
                );
                if let Some(route) = next {
                    match route {
                        Route::Wake => cancelled_capture(&mut script, Vec::new()).await,
                        // The key stays down: its release would be told as too quick a press.
                        Route::Audio => {
                            press_audio(&mut script, true).await;
                            script.link.send(Control::Cancel);
                        }
                        Route::Command => {
                            script.link.command.press().unwrap();
                            status_until(
                                &mut script.status,
                                "the command did not start",
                                |status| matches!(status, Status::Starting { .. }),
                            )
                            .await;
                            script.link.send(Control::Cancel);
                        }
                    }
                    settled(&script).await;
                    assert_eq!(
                        shown_headline(&script.status.borrow()),
                        Some("Status overlay unavailable"),
                        "{label}: the overlay failure waits for the refusal to go"
                    );
                }
                script.stop().await;
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn the_runner_reports_an_overlay_failure_and_clears_it_on_recovery() {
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
