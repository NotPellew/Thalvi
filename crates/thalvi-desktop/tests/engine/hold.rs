//! The hold key: release, limits, `AltGr`, pre-roll and the audio queued around a release.

use std::time::Duration;

use thalvi_desktop::capture::CaptureRoute;
use thalvi_desktop::control::{CommandCapture, command_input};
use thalvi_desktop::cues::Cue;
use thalvi_desktop::engine::{CaptureError, CaptureOutcome, EngineState, WakeTrigger};
use thalvi_desktop::frame::Frame;
use thalvi_desktop::hold::{
    Action, Cutoff, HoldInput, KeyBind, KeyMode, KeyName, Presses, Refusal,
};
use thalvi_desktop::metrics::Recorder;
use thalvi_desktop::recognizer::FakeCall;
use thalvi_desktop::wake::WakeEvent;
use tokio::task::LocalSet;

use super::*;

#[tokio::test(start_paused = true)]
async fn releasing_the_key_pastes_what_was_said_without_a_countdown_or_enter() {
    use Say::{Final, Partial};
    // (what was said and when, release, expected outcome, when the cue that ends the capture starts)
    type Case = (&'static [(u64, Say)], u64, CaptureOutcome, Cue, u64);
    let cases: [Case; 5] = [
        (
            &[(1000, Partial("hello world"))],
            1200,
            accepted(CaptureRoute::Paste, "hello world"),
            Cue::Accepted,
            1600,
        ),
        (
            &[(1000, Partial("hello world")), (1250, Final("hello world"))],
            1200,
            accepted(CaptureRoute::Paste, "hello world"),
            Cue::Accepted,
            1250,
        ),
        (
            &[(800, Final("first line")), (1250, Final("second line"))],
            1200,
            accepted(CaptureRoute::Paste, "first line second line"),
            Cue::Accepted,
            1250,
        ),
        (
            &[(800, Final("first line")), (1000, Partial("second line"))],
            1200,
            accepted(CaptureRoute::Paste, "first line second line"),
            Cue::Accepted,
            1600,
        ),
        // The shortest hold that dictates is MIN_HOLD, 300 ms.
        (
            &[(250, Partial("ok"))],
            300,
            accepted(CaptureRoute::Paste, "ok"),
            Cue::Accepted,
            800,
        ),
    ];
    LocalSet::new()
        .run_until(async {
            for (case, (said, release, expected, cue, cue_at)) in cases.into_iter().enumerate() {
                let label = format!("case {case}, released at {release}");
                let (mut rig, engine, frames) = Rig::new("{}");
                let task = hold_task(engine, frames);
                rig.hold().await;
                for &(at, say) in said.iter().filter(|(at, _)| *at < release) {
                    rig.say(at, say).await;
                }
                rig.release(release).await;
                for &(at, say) in said.iter().filter(|(at, _)| *at >= release) {
                    rig.say(at, say).await;
                }
                assert!(
                    !task.is_finished(),
                    "{label}: the capture is still open at the release"
                );
                rig.at(cue_at).await;
                assert_eq!(rig.started(cue), [cue_at], "{label}");
                assert_eq!(rig.started(Cue::Provisional).len(), 0, "{label}");
                assert_eq!(finished(task).await, expected, "{label}");
                assert_eq!(rig.notices(), Vec::<String>::new(), "{label}");
                assert!(rig.gate.is_enabled(), "{label}");
                assert_eq!(rig.state(), EngineState::Listening, "{label}");
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_hold_kept_through_the_silence_limit_reports_the_silence_and_keeps_its_text() {
    LocalSet::new()
        .run_until(async {
            let (mut rig, engine, frames) = Rig::new("{}");
            let task = hold_task(engine, frames);
            rig.hold().await;
            rig.say(1000, Say::Final("Hello world")).await;
            rig.feed_until(60_900, Kind::Quiet).await;
            assert!(!task.is_finished());
            rig.feed_until(61_100, Kind::Quiet).await;
            let error = CaptureError::HeldSilence(Duration::from_secs(60));
            assert_eq!(error.to_string(), "Stopped after 1 minute of silence.");
            assert_eq!(
                finished(task).await,
                CaptureOutcome::Failed {
                    error,
                    recoverable_text: Some("Hello world".to_owned())
                }
            );
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_hold_with_no_speech_or_under_the_minimum_pastes_nothing_and_says_why() {
    // (recognizer ready, speech, release, what the user is told)
    type Case = (bool, Option<(u64, Say)>, u64, CaptureError);
    let cases: [Case; 6] = [
        (false, None, 150, CaptureError::HoldTooShort),
        (
            true,
            Some((250, Say::Partial("ok"))),
            299,
            CaptureError::HoldTooShort,
        ),
        (true, None, 1000, CaptureError::NothingHeard),
        (
            true,
            Some((500, Say::Partial("  "))),
            1000,
            CaptureError::NothingHeard,
        ),
        (false, None, 300, CaptureError::NothingHeard),
        (false, None, 400, CaptureError::NothingHeard),
    ];
    LocalSet::new()
        .run_until(async {
            for (case, (ready, said, release, error)) in cases.into_iter().enumerate() {
                let label = format!("case {case}");
                let (mut rig, engine, frames) = Rig::new("{}");
                let task = hold_task(engine, frames);
                rig.press().await;
                if ready {
                    rig.server.ready();
                    settle().await;
                    rig.at(230).await;
                }
                if let Some((at, say)) = said {
                    rig.say(at, say).await;
                }
                rig.release(release).await;
                // Words still being recognized get the tail; with none, the capture ends at once
                // or when the tail is over.
                let ended = if ready && release >= 300 {
                    release + 500
                } else {
                    release
                };
                rig.at(ended).await;
                assert_eq!(rig.started(Cue::Error), [ended], "{label}");
                assert_eq!(rig.started(Cue::Accepted).len(), 0, "{label}");
                assert_eq!(
                    finished(task).await,
                    CaptureOutcome::Failed {
                        error: error.clone(),
                        recoverable_text: None
                    },
                    "{label}"
                );
                assert!(rig.gate.is_enabled(), "{label}");
            }
        })
        .await;
}

#[test]
fn a_held_press_waits_only_until_it_is_taken_or_its_key_is_up() {
    let (key, state) = HoldInput::new();
    let mut presses = Presses::new(state);
    assert!(!presses.hold_waits(), "no press");
    key.set(true);
    assert!(presses.hold_waits(), "held and not taken");
    assert!(presses.take().is_some());
    assert!(!presses.hold_waits(), "held and taken");
    key.set(false);
    key.set(true);
    assert!(presses.hold_waits(), "held again");
    key.set(false);
    assert!(!presses.hold_waits(), "up again");
}

#[tokio::test(start_paused = true)]
async fn a_press_right_after_a_hold_that_heard_nothing_dictates() {
    // (recognizer ready, first release, second press, when the first capture's error cue starts,
    // what the first hold is told)
    type Case = (bool, u64, u64, Option<u64>, CaptureError);
    let cases: [Case; 6] = [
        // The key bounced: down again before anyone looked.
        (false, 100, 100, None, CaptureError::HoldTooShort),
        // While the caller settles the first capture, before it listens again.
        (false, 100, 110, Some(100), CaptureError::HoldTooShort),
        // While the error cue plays.
        (true, 100, 170, Some(100), CaptureError::HoldTooShort),
        (false, 400, 470, Some(400), CaptureError::NothingHeard),
        // While the recognizer still has its time to answer a silent hold.
        (true, 1000, 1100, None, CaptureError::NothingHeard),
        // Once that time is over.
        (true, 1000, 1300, Some(1250), CaptureError::NothingHeard),
    ];
    LocalSet::new()
        .run_until(async {
            for (case, (ready, release, press, cue, error)) in cases.into_iter().enumerate() {
                let label = format!("case {case}");
                let (mut rig, mut engine, mut frames) = Rig::new("{}");
                rig.cues.mutes(&rig.gate);
                let task = tokio::task::spawn_local(async move {
                    assert_eq!(engine.listen(&mut frames).await.unwrap(), WakeTrigger::Key);
                    let first = capture(&mut engine, &mut frames, None).await;
                    tokio::time::sleep(ms(20)).await;
                    assert_eq!(engine.listen(&mut frames).await.unwrap(), WakeTrigger::Key);
                    let second = capture(&mut engine, &mut frames, None).await;
                    engine.finish().await;
                    (first, second)
                });
                rig.press().await;
                if ready {
                    rig.server.ready();
                    settle().await;
                }
                rig.at(release).await;
                rig.key.set(false);
                for at in (release..=press).step_by(10).skip(1) {
                    settle().await;
                    rig.at(at).await;
                }
                rig.server.connect_again();
                rig.key.set(true);
                settle().await;
                rig.at(press + 30).await;
                assert_eq!(
                    rig.started(Cue::Error),
                    cue.into_iter().collect::<Vec<_>>(),
                    "{label}"
                );
                assert!(rig.gate.is_enabled(), "{label}: the microphone is open");
                let before = rig.sent().len();
                rig.server.ready();
                settle().await;
                rig.feed_until(press + 1000, Kind::Voice).await;
                assert!(
                    rig.sent().len() >= before + 11,
                    "{label}: the speech reached the recognizer"
                );
                rig.finals("hello").await;
                rig.release(press + 1010).await;
                rig.at(press + 2000).await;
                let (first, second) = finished(task).await;
                assert_eq!(first, failed(error), "{label}");
                assert_eq!(second, accepted(CaptureRoute::Paste, "hello"), "{label}");
                assert_eq!(rig.notices(), Vec::<String>::new(), "{label}");
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn cancelling_a_hold_from_outside_ends_it_cancelled_and_the_release_does_nothing_more() {
    LocalSet::new()
        .run_until(async {
            let (mut rig, mut engine, mut frames) = Rig::new("{}");
            let task = tokio::task::spawn_local(async move {
                let trigger = engine.listen(&mut frames).await.unwrap();
                assert_eq!(trigger, WakeTrigger::Key);
                let outcome = capture(&mut engine, &mut frames, None).await;
                // The key is still down; listening goes on without starting anything.
                let next =
                    tokio::time::timeout(Duration::from_secs(30), engine.listen(&mut frames)).await;
                (outcome, next.is_err())
            });
            rig.hold().await;
            rig.say(800, Say::Final("draft words")).await;
            rig.say(1000, Say::Final("never mind")).await;
            assert!(
                !task.is_finished(),
                "never mind is dictated text during a hold"
            );
            assert_eq!(
                rig.state(),
                EngineState::Capturing {
                    committed: "draft words never mind".to_owned(),
                    partial: None,
                    notice: None,
                }
            );
            rig.handle.cancel();
            settle().await;
            rig.release(2000).await;
            let (outcome, kept_listening) = finished(task).await;
            assert_eq!(
                outcome,
                CaptureOutcome::Cancelled {
                    dictated: Some("draft words never mind".to_owned())
                }
            );
            assert!(
                kept_listening,
                "neither the release nor the held key started a capture"
            );
            assert_eq!(rig.started(Cue::Accepted).len(), 0);
            assert_eq!(rig.started(Cue::Provisional).len(), 0);
            assert_eq!(rig.server.calls().last(), Some(&FakeCall::Cancel));
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn spoken_endings_are_text_during_a_hold_and_act_after_the_wake_word() {
    const CUSTOM: &str = r#"{"endings": {"paste": "paste", "write it": "write", "send it": "submit",
        "make it so": "task", "drop last": "scratch", "forget it": "cancel"}}"#;
    // (config, what is said, what the same words do after the wake word; a hold
    // always pastes everything that was said)
    let cases: [(&str, &str, CaptureOutcome); 7] = [
        (
            "{}",
            "fix the bug never mind",
            CaptureOutcome::Cancelled {
                dictated: Some("fix the bug".to_owned()),
            },
        ),
        (
            "{}",
            "open example.com do that",
            accepted(CaptureRoute::Task, "open example.com"),
        ),
        (
            "{}",
            "send the note submit",
            accepted(CaptureRoute::Submit, "send the note"),
        ),
        (
            "{}",
            "keep this paste that",
            accepted(CaptureRoute::Paste, "keep this"),
        ),
        (
            CUSTOM,
            "fix the bug forget it",
            CaptureOutcome::Cancelled {
                dictated: Some("fix the bug".to_owned()),
            },
        ),
        (
            CUSTOM,
            "open example.com make it so",
            accepted(CaptureRoute::Task, "open example.com"),
        ),
        (
            "{}",
            "open google.com",
            accepted(CaptureRoute::Task, "open google.com"),
        ),
    ];
    LocalSet::new()
        .run_until(async {
            for (config, said, wake_outcome) in cases {
                let (mut rig, engine, frames) = Rig::new(config);
                let task = hold_task(engine, frames);
                rig.hold().await;
                rig.say(1000, Say::Final(said)).await;
                rig.release(1200).await;
                rig.at(1600).await;
                assert_eq!(rig.started(Cue::Accepted), [1600], "hold: {said}");
                assert_eq!(rig.started(Cue::Provisional).len(), 0, "hold: {said}");
                assert_eq!(
                    finished(task).await,
                    accepted(CaptureRoute::Paste, said),
                    "hold: {said}"
                );

                let (mut rig, engine, frames) = Rig::new(config);
                let task = capture_task(engine, frames);
                rig.open().await;
                rig.feed_until(1000, Kind::Quiet).await;
                rig.finals(said).await;
                rig.show_live_submit().await;
                rig.feed_until(4000, Kind::Quiet).await;
                assert_eq!(finished(task).await, wake_outcome, "wake word: {said}");
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn key_auto_repeat_during_a_hold_starts_nothing() {
    LocalSet::new()
        .run_until(async {
            let (mut rig, engine, frames) = Rig::new("{}");
            let task = hold_task(engine, frames);
            rig.hold().await;
            rig.say(1000, Say::Partial("hello")).await;
            for _ in 0..5 {
                rig.key.set(true);
                settle().await;
            }
            assert_eq!(
                rig.notices(),
                Vec::<String>::new(),
                "a repeat is not a press"
            );
            assert!(matches!(rig.state(), EngineState::Capturing { .. }));
            rig.release(1200).await;
            rig.at(1450).await;
            assert_eq!(finished(task).await, accepted(CaptureRoute::Paste, "hello"));
            assert_eq!(rig.started(Cue::Wake).len(), 1, "no second capture started");
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn an_interrupted_listener_keeps_a_hold_or_reports_a_tap_before_it_resumes() {
    for (tapped, stopped, resumed, commanded) in [
        (false, false, false, false),
        (true, false, false, false),
        (false, true, false, false),
        (true, true, false, false),
        (false, true, true, false),
        (true, true, true, false),
        (true, false, false, true),
        (true, true, false, true),
    ] {
        let (mut rig, mut engine, mut frames) = Rig::new("{}");
        let mut first = Box::pin(engine.listen(&mut frames));
        tokio::select! {
            biased;
            result = &mut first => panic!("listener ended: {result:?}"),
            () = std::future::ready(()) => {}
        }
        assert_eq!(rig.wake.resets(), 1);
        drop(first);
        rig.key.set(true);
        if tapped {
            rig.key.set(false);
        }
        if stopped {
            let mut presses = engine.stop_listening();
            assert_eq!(
                u64::from(presses.take().is_some()) + presses.take_lost(),
                1,
                "closing the microphone hands its pending press to the caller"
            );
            if resumed {
                engine.resume_listening(presses);
            }
        }
        if commanded {
            let (end, input) = command_input();
            end.set(false);
            rig.server.ready();
            assert_eq!(
                engine.capture_control(&mut frames, input).await,
                CommandCapture::Failed(CaptureError::NothingHeard, None)
            );
        }
        let result = tokio::time::timeout(ms(5), engine.listen(&mut frames)).await;
        if tapped || stopped {
            assert!(result.is_err(), "a released tap must not capture");
            assert_eq!(
                engine.take_ignored(),
                [],
                "a tap while listening is told when it happens, not left to a capture"
            );
            assert_eq!(
                rig.notices(),
                if tapped && !stopped {
                    vec![Refusal::TooQuick.notice().to_owned()]
                } else {
                    vec![]
                }
            );
            if !tapped {
                rig.key.set(false);
            }
            rig.key.set(true);
            assert_eq!(
                tokio::time::timeout(ms(5), engine.listen(&mut frames))
                    .await
                    .unwrap()
                    .unwrap(),
                WakeTrigger::Key,
                "the next fresh press still captures"
            );
        } else {
            assert_eq!(
                result.unwrap().unwrap(),
                WakeTrigger::Key,
                "HANDOFF_PRESS_SILENTLY_DROPPED"
            );
            assert_eq!(engine.take_ignored(), []);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_tap_before_a_held_press_is_told_once_and_kept_out_of_its_capture() {
    LocalSet::new()
        .run_until(async {
            let (mut rig, mut engine, mut frames) = Rig::new("{}");
            let trigger = {
                let mut listening = Box::pin(engine.listen(&mut frames));
                tokio::select! {
                    biased;
                    result = &mut listening => panic!("listener ended: {result:?}"),
                    () = std::future::ready(()) => {}
                }
                settle().await;
                rig.key.set(true);
                rig.key.set(false);
                rig.key.set(true);
                tokio::time::timeout(ms(5), &mut listening)
                    .await
                    .expect("the held press must start a capture")
                    .unwrap()
            };
            assert_eq!(trigger, WakeTrigger::Key);
            assert_eq!(
                rig.notices(),
                [Refusal::TooQuick.notice()],
                "the idle tap is told when the held press is taken"
            );
            let task = tokio::task::spawn_local(async move {
                let outcome = capture(&mut engine, &mut frames, None).await;
                let ignored = engine.take_ignored();
                engine.finish().await;
                (outcome, ignored)
            });
            settle().await;
            rig.server.ready();
            rig.at(100).await;
            rig.key.set(false);
            settle().await;
            let (outcome, ignored) = finished(task).await;
            assert_eq!(outcome, failed(CaptureError::HoldTooShort));
            assert_eq!(
                ignored,
                [],
                "the idle tap is not left to the capture started by the hold"
            );
            assert_eq!(
                rig.notices(),
                [Refusal::TooQuick.notice()],
                "the capture does not report the idle tap as a refusal"
            );
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_new_press_after_the_callers_last_check_survives_resuming_the_listener() {
    let (rig, mut engine, mut frames) = Rig::new("{}");
    let mut presses = engine.stop_listening();
    rig.key.set(true);
    assert!(
        presses.take().is_some(),
        "the caller accounts for the first press"
    );
    rig.key.set(false);
    rig.key.set(true);
    engine.resume_listening(presses);
    assert_eq!(
        tokio::time::timeout(ms(5), engine.listen(&mut frames))
            .await
            .expect("the next press must start a hold")
            .unwrap(),
        WakeTrigger::Key
    );
    assert!(
        engine.take_ignored().is_empty(),
        "the first press is counted only once"
    );
}

#[tokio::test(start_paused = true)]
async fn a_key_already_down_when_listening_starts_waits_for_its_next_press() {
    LocalSet::new()
        .run_until(async {
            let (rig, mut engine, mut frames) = Rig::new("{}");
            // Pressed while a delivery ran: the caller reported it, and it must not start later.
            rig.key.set(true);
            let task = tokio::task::spawn_local(async move { engine.listen(&mut frames).await });
            settle().await;
            assert!(!task.is_finished(), "a key held from before starts nothing");
            rig.key.set(false);
            settle().await;
            assert!(!task.is_finished(), "its release starts nothing");
            rig.key.set(true);
            settle().await;
            assert_eq!(finished(task).await.unwrap(), WakeTrigger::Key);
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn holds_record_their_start_end_and_how_the_key_decided() {
    LocalSet::new()
        .run_until(async {
            let dir = record_dir("hold");
            let recorder = Recorder::in_dir(AUDIO_AND_METRICS, &dir).unwrap();
            let (mut rig, engine, frames) = Rig::recording("{}", recorder);
            let task = hold_task(engine, frames);
            rig.hold().await;
            rig.feed_until(960, Kind::Voice).await;
            rig.say(1000, Say::Partial("hello")).await;
            let spoken = rig.sent().len();
            rig.release(1200).await;
            assert!(rig.sent().len() > spoken, "the release sends silence");
            rig.at(1450).await;
            assert_eq!(finished(task).await, accepted(CaptureRoute::Paste, "hello"));
            assert_eq!(
                std::fs::metadata(dictation_dirs(&dir).pop().unwrap().join("speech.wav"))
                    .unwrap()
                    .len(),
                44 + 2560 * u64::try_from(spoken).unwrap(),
                "the silence sent at the release is not recorded as speech"
            );
            let lines = read_lines(&dir.join("metrics.jsonl"));
            let seen = events(&lines);
            for expected in [
                ("desktop_hold_start", "ok"),
                ("desktop_hold_end", "released"),
                ("desktop_capture_flow", "ok"),
            ] {
                assert!(
                    seen.contains(&(expected.0.to_owned(), expected.1.to_owned())),
                    "{expected:?} missing from {seen:?}"
                );
            }
            assert!((duration_of(&lines, "desktop_hold_end") - 1200.0).abs() < 0.5);

            let dir = record_dir("hold-short");
            let recorder = Recorder::in_dir(METRICS_ONLY, &dir).unwrap();
            let (rig, engine, frames) = Rig::recording("{}", recorder);
            let task = hold_task(engine, frames);
            rig.press().await;
            rig.release(100).await;
            assert!(matches!(
                finished(task).await,
                CaptureOutcome::Failed { .. }
            ));
            let lines = read_lines(&dir.join("metrics.jsonl"));
            let seen = events(&lines);
            for expected in [
                ("desktop_hold_end", "too_short"),
                ("desktop_wake_nothing", "hold_too_short"),
            ] {
                assert!(
                    seen.contains(&(expected.0.to_owned(), expected.1.to_owned())),
                    "{expected:?} missing from {seen:?}"
                );
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_hold_sends_what_is_said_over_its_start_cue() {
    LocalSet::new()
        .run_until(async {
            let (mut rig, engine, frames) = Rig::new("{}");
            rig.cues.mutes(&rig.gate);
            let task = hold_task(engine, frames);
            rig.press().await;
            rig.server.ready();
            settle().await;
            // Said while the cue plays: the user talks from the press on.
            rig.at(100).await;
            rig.feed.send(quiet(5));
            settle().await;
            rig.at(230).await;
            rig.at(240).await;
            rig.feed.send(quiet(9));
            settle().await;
            assert_eq!(tags(&rig.sent()), [5, 9]);
            rig.handle.cancel();
            assert_eq!(
                finished(task).await,
                CaptureOutcome::Cancelled { dictated: None }
            );
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn the_wake_word_starts_a_capture_only_with_wake_words_on_and_the_hold_key_always_does() {
    #[derive(Clone, Copy)]
    enum Input {
        Wake,
        Hold,
        WakeThenHold,
        PasteLast,
    }
    use Input::{Hold, PasteLast, Wake, WakeThenHold};
    const OFF: &str = r#"{"wake": {"enabled": false}}"#;
    // (config, switched before listening, input, what listen returns, whether the wake model scored)
    let cases = [
        ("{}", None, Wake, Some(WakeTrigger::Capture), true),
        ("{}", None, Hold, Some(WakeTrigger::Key), true),
        (OFF, None, Wake, None, false),
        (OFF, None, Hold, Some(WakeTrigger::Key), false),
        (OFF, None, WakeThenHold, Some(WakeTrigger::Key), false),
        ("{}", Some(false), Wake, None, false),
        (OFF, Some(true), Wake, Some(WakeTrigger::Capture), true),
        (
            OFF,
            None,
            PasteLast,
            Some(WakeTrigger::PasteLast(Cutoff::default())),
            false,
        ),
    ];
    LocalSet::new()
        .run_until(async {
            for (case, (config, switched, input, expected, scored)) in cases.into_iter().enumerate()
            {
                let (rig, mut engine, mut frames) = Rig::new(config);
                if let Some(on) = switched {
                    engine.set_wake_words(on);
                }
                let task =
                    tokio::task::spawn_local(
                        async move { engine.listen(&mut frames).await.unwrap() },
                    );
                hear(&rig, 1, 3).await;
                if matches!(input, Wake | WakeThenHold) {
                    rig.wake.fire(WakeEvent::Capture);
                    hear(&rig, 4, 5).await;
                }
                if matches!(input, Hold | WakeThenHold) {
                    rig.press().await;
                }
                if matches!(input, PasteLast) {
                    rig.key.set_action(Action::PasteLast, true);
                    settle().await;
                }
                if let Some(trigger) = expected {
                    let heard = finished(task).await;
                    let kind = std::mem::discriminant::<WakeTrigger>;
                    assert_eq!(kind(&heard), kind(&trigger), "case {case}");
                    if let WakeTrigger::PasteLast(release) = heard {
                        assert!(release.passed(), "the paste-last command holds no key");
                    }
                } else {
                    assert!(!task.is_finished(), "case {case}: the wake word started it");
                    task.abort();
                }
                assert_eq!(rig.wake.scored() > 0, scored, "case {case}");
            }
        })
        .await;
}

/// The `AltGr` row the engine tests press directly, as the Windows hook would.
fn altgr() -> KeyBind {
    KeyBind::new(
        Action::Dictate,
        KeyMode::Hold,
        KeyName::parse("AltRight").unwrap(),
    )
}

#[tokio::test(start_paused = true)]
async fn a_hold_that_waited_to_be_told_from_a_chord_keeps_the_words_said_meanwhile() {
    LocalSet::new()
        .run_until(async {
            let (mut rig, engine, frames) = Rig::new("{}");
            let task = hold_task(engine, frames);
            settle().await;
            // AltGr goes down alone; the user starts talking before the wait is over.
            let wait = rig.key.press_alone(0);
            rig.at(80).await;
            rig.feed.send(quiet(3));
            settle().await;
            rig.at(160).await;
            rig.feed.send(quiet(4));
            settle().await;
            rig.at(200).await;
            rig.key.confirm_alone(0, &altgr(), wait);
            settle().await;
            rig.server.ready();
            settle().await;
            // The cue plays from 200 to 430, and what is said over it is sent too.
            rig.at(300).await;
            rig.feed.send(quiet(5));
            settle().await;
            rig.at(440).await;
            rig.at(450).await;
            rig.feed.send(quiet(9));
            settle().await;
            assert_eq!(tags(&rig.sent()), [3, 4, 5, 9]);
            rig.handle.cancel();
            assert_eq!(
                finished(task).await,
                CaptureOutcome::Cancelled { dictated: None }
            );
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn an_immediate_key_start_keeps_six_frames_of_pre_roll_heard_before_the_press() {
    LocalSet::new()
        .run_until(async {
            for mode in [KeyMode::Hold, KeyMode::Toggle, KeyMode::Start] {
                let (mut rig, engine, frames) = Rig::new("{}");
                let task = hold_task(engine, frames);
                settle().await;
                for tag in 1..=8 {
                    rig.feed.send(quiet(tag));
                    settle().await;
                }
                rig.press_row(0, &bind(Action::Dictate, mode, "F9")).await;
                rig.server.ready();
                settle().await;
                rig.at(100).await;
                rig.feed.send(quiet(10));
                settle().await;
                rig.at(240).await;
                rig.feed.send(quiet(11));
                settle().await;
                assert_eq!(tags(&rig.sent()), [3, 4, 5, 6, 7, 8, 10, 11], "{mode:?}");
                rig.handle.cancel();
                assert_eq!(
                    finished(task).await,
                    CaptureOutcome::Cancelled { dictated: None }
                );
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn nothing_spoken_after_the_release_reaches_the_recognizer_but_the_words_already_sent_finish()
{
    LocalSet::new()
        .run_until(async {
            let (mut rig, engine, frames) = Rig::new("{}");
            let task = hold_task(engine, frames);
            rig.hold().await;
            rig.say(1000, Say::Partial("hello")).await;
            rig.release(1200).await;
            let before = rig.sent().len();
            // An aside: the recognizer must never hear it.
            rig.feed_until(1400, Kind::Voice).await;
            assert_eq!(rig.sent().len(), before, "audio after the release was sent");
            rig.finals("hello there").await;
            rig.at(1450).await;
            assert_eq!(
                finished(task).await,
                accepted(CaptureRoute::Paste, "hello there")
            );
        })
        .await;
}

#[derive(Clone, Copy)]
enum Connect {
    /// The recognizer is still connecting when the key comes up, and is ready long after.
    Pending,
    /// The connection completes before the engine has looked at the frames or the release.
    SamePoll,
    /// The recognizer was ready before the speech began.
    AlreadyReady,
}

#[tokio::test(start_paused = true)]
async fn a_hold_sends_what_was_queued_before_its_release_and_nothing_queued_after_it() {
    use Connect::{AlreadyReady, Pending, SamePoll};
    use Kind::{Quiet, Voice};
    // (connect, queued before the release, queued after it before the engine looked,
    // whether the recognizer is sent the former, whether the words are pasted)
    type Case = (Connect, Kind, Kind, bool, bool);
    let cases: [Case; 12] = [
        (Pending, Voice, Quiet, true, true),
        (Pending, Voice, Voice, true, true),
        (Pending, Quiet, Quiet, false, false),
        (Pending, Quiet, Voice, false, false),
        (SamePoll, Voice, Quiet, true, true),
        (SamePoll, Voice, Voice, true, true),
        (SamePoll, Quiet, Quiet, false, false),
        (SamePoll, Quiet, Voice, false, false),
        (AlreadyReady, Voice, Quiet, true, true),
        (AlreadyReady, Voice, Voice, true, true),
        (AlreadyReady, Quiet, Quiet, true, false),
        (AlreadyReady, Quiet, Voice, true, false),
    ];
    LocalSet::new()
        .run_until(async {
            for tap in [false, true] {
                for (case, (connect, before, after, sent, pasted)) in cases.into_iter().enumerate()
                {
                    let label = format!("case {case}, with a full tap while pending: {tap}");
                    let (mut rig, mut engine, mut frames) = Rig::new("{}");
                    let task = tokio::task::spawn_local(async move {
                        assert_eq!(engine.listen(&mut frames).await.unwrap(), WakeTrigger::Key);
                        let outcome = capture(&mut engine, &mut frames, None).await;
                        let ignored = engine.take_ignored();
                        engine.finish().await;
                        (outcome, ignored)
                    });
                    rig.press().await;
                    if matches!(connect, AlreadyReady) {
                        rig.server.ready();
                        settle().await;
                    }
                    rig.at(600).await;
                    for id in 3..8 {
                        rig.feed.send(before.frame(id));
                    }
                    rig.key.set(false);
                    for id in 8..13 {
                        rig.feed.send(after.frame(id));
                    }
                    if tap {
                        rig.key.set(true);
                        rig.key.set(false);
                    }
                    match connect {
                        Pending => {
                            settle().await;
                            rig.at(1000).await;
                            rig.server.ready();
                        }
                        SamePoll => rig.server.ready(),
                        AlreadyReady => {}
                    }
                    settle().await;
                    let queued: Vec<Frame> = (3..8).map(|id| before.frame(id)).collect();
                    let mut expected = if sent { tags(&queued) } else { vec![] };
                    if sent {
                        expected.extend(std::iter::repeat_n(0, 10));
                    }
                    assert_eq!(tags(&rig.sent()), expected, "{label}: frames sent");
                    if pasted {
                        rig.partial("hello world").await;
                    }
                    rig.at(1500).await;
                    let (outcome, ignored) = finished(task).await;
                    let expected_outcome = if pasted {
                        accepted(CaptureRoute::Paste, "hello world")
                    } else {
                        CaptureOutcome::Failed {
                            error: CaptureError::NothingHeard,
                            recoverable_text: None,
                        }
                    };
                    assert_eq!(outcome, expected_outcome, "{label}");
                    assert_eq!(
                        tags(&rig.sent()),
                        expected,
                        "{label}: frames sent by the end"
                    );
                    let refused: Vec<Refusal> = if tap {
                        vec![Refusal::Capturing]
                    } else {
                        vec![]
                    };
                    assert_eq!(ignored, refused, "{label}");
                    let told: Vec<&str> = refused.iter().map(|r| r.notice()).collect();
                    assert_eq!(rig.notices(), told, "{label}");
                }
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_hold_abandoned_before_its_capture_leaves_nothing_for_the_next_wake_capture() {
    LocalSet::new()
        .run_until(async {
            let (mut rig, mut engine, mut frames) = Rig::new("{}");
            let task = tokio::task::spawn_local(async move {
                assert_eq!(engine.listen(&mut frames).await.unwrap(), WakeTrigger::Key);
                // A cancel landed while the window was bound: the capture never ran.
                assert_eq!(
                    engine.listen(&mut frames).await.unwrap(),
                    WakeTrigger::Capture
                );
                let outcome = capture(&mut engine, &mut frames, None).await;
                engine.finish().await;
                outcome
            });
            rig.press().await;
            rig.key.set(false);
            settle().await;
            // The caller reopens the gate the hold's start shut.
            rig.gate.set_enabled(true);
            rig.open().await;
            rig.feed_until(1000, Kind::Quiet).await;
            rig.finals("Hello").await;
            rig.feed_until(1500, Kind::Quiet).await;
            rig.finals("world paste that").await;
            rig.feed_until(3000, Kind::Quiet).await;
            assert_eq!(
                finished(task).await,
                accepted(CaptureRoute::Paste, "Hello world")
            );
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn presses_that_start_nothing_are_told_counted_and_left_to_the_caller() {
    LocalSet::new()
        .run_until(async {
            let dir = record_dir("presses-ignored");
            let recorder = Recorder::in_dir(METRICS_ONLY, &dir).unwrap();
            let (mut rig, mut engine, mut frames) = Rig::recording("{}", recorder);
            let task = tokio::task::spawn_local(async move {
                let trigger = engine.listen(&mut frames).await.unwrap();
                assert_eq!(trigger, WakeTrigger::Capture);
                let outcome = capture(&mut engine, &mut frames, None).await;
                let ignored = engine.take_ignored();
                engine.finish().await;
                (outcome, ignored)
            });
            // Pressed and released before the engine looked: no hold, and no silence either.
            settle().await;
            rig.key.set(true);
            rig.key.set(false);
            settle().await;
            assert_eq!(rig.notices(), [Refusal::TooQuick.notice()]);
            rig.open().await;
            rig.feed_until(1000, Kind::Quiet).await;
            rig.finals("Hello").await;
            // During a dictation by wake word, a press is refused, its release is not another
            // press, and one that was over already is refused too.
            rig.key.set(true);
            settle().await;
            rig.key.set(false);
            settle().await;
            rig.key.set(true);
            rig.key.set(false);
            settle().await;
            rig.finals("never mind").await;
            let (outcome, ignored) = finished(task).await;
            assert_eq!(
                outcome,
                CaptureOutcome::Cancelled {
                    dictated: Some("Hello".to_owned())
                }
            );
            assert_eq!(
                ignored,
                [Refusal::Capturing, Refusal::Capturing],
                "the idle tap was told when it happened, not left to this capture"
            );
            assert_eq!(
                rig.notices(),
                [
                    Refusal::TooQuick.notice(),
                    Refusal::Capturing.notice(),
                    Refusal::Capturing.notice()
                ]
            );
            let lines = read_lines(&dir.join("metrics.jsonl"));
            let refused: Vec<(String, u64)> = lines
                .iter()
                .filter(|line| line["event"] == "desktop_hold_start")
                .map(|line| {
                    assert_eq!(line["outcome"], "refused");
                    (
                        line["reason"].as_str().unwrap().to_owned(),
                        line["count"].as_u64().unwrap(),
                    )
                })
                .collect();
            assert_eq!(
                refused,
                [
                    ("too_quick".to_owned(), 1),
                    ("capturing".to_owned(), 1),
                    ("capturing".to_owned(), 1)
                ]
            );
        })
        .await;
}
