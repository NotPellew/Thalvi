//! Toggle, start and stop keys.

use thalvi_desktop::audio::AudioError;
use thalvi_desktop::capture::CaptureRoute;
use thalvi_desktop::engine::WakeTrigger;
use thalvi_desktop::hold::{Action, KeyMode, Refusal};
use thalvi_desktop::metrics::Recorder;
use tokio::task::LocalSet;

use super::*;

#[tokio::test(start_paused = true)]
async fn a_toggle_key_starts_on_a_press_and_ends_and_pastes_on_the_next() {
    LocalSet::new()
        .run_until(async {
            let dir = record_dir("toggle-metrics");
            let recorder = Recorder::in_dir(METRICS_ONLY, &dir).unwrap();
            let (mut rig, engine, frames) = Rig::recording("{}", recorder);
            let toggle = bind(Action::Dictate, KeyMode::Toggle, "F9");
            let task = capture_in(engine, frames, WakeTrigger::Key, None);
            settle().await;
            rig.press_row(0, &toggle).await;
            rig.server.ready();
            settle().await;
            rig.at(230).await;
            rig.say(300, Say::Final("hello")).await;
            rig.press_row(0, &toggle).await;
            rig.at(700).await;
            assert_eq!(finished(task).await, accepted(CaptureRoute::Paste, "hello"));

            let lines = read_lines(&dir.join("metrics.jsonl"));
            let start = lines
                .iter()
                .find(|line| line["event"] == "desktop_hold_start")
                .expect("a hold start");
            assert_eq!(start["mode"], "toggle");
            assert_eq!(start["action"], "dictate");
            let end = lines
                .iter()
                .find(|line| line["event"] == "desktop_hold_end")
                .expect("a hold end");
            assert_eq!(end["outcome"], "toggled");
            assert_eq!(end["mode"], "toggle");
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_stop_key_ends_a_capture_started_by_another_rows_action_and_delivers_that_action() {
    LocalSet::new()
        .run_until(async {
            let (mut rig, engine, frames) = Rig::new("{}");
            let dictate = bind(Action::Dictate, KeyMode::Toggle, "F8");
            let stop = bind(Action::Write, KeyMode::Stop, "F7");
            let task = capture_in(engine, frames, WakeTrigger::Key, None);
            settle().await;
            rig.press_row(0, &dictate).await;
            rig.server.ready();
            settle().await;
            rig.at(230).await;
            rig.say(300, Say::Final("dear team")).await;
            rig.feed.send(quiet(90));
            rig.key.key(1, &stop, true);
            rig.feed.send(quiet(91));
            rig.feed.send(quiet(92));
            rig.at(700).await;
            assert_eq!(
                finished(task).await,
                accepted(CaptureRoute::Paste, "dear team"),
                "the Stop row is a Write row, but the capture started as Dictate"
            );
            let sent = tags(&rig.sent());
            assert!(
                sent.contains(&90),
                "audio before the press is heard: {sent:?}"
            );
            assert!(
                !sent.contains(&91) && !sent.contains(&92),
                "audio queued after the Stop press is cut: {sent:?}"
            );
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_press_that_ends_a_capture_while_the_recognizer_connects_cuts_the_audio_there() {
    // (the starting key's mode, the ending key's row and mode, whether the starting key comes up
    // after it while the recognizer still connects)
    let cases = [
        (KeyMode::Toggle, 0, KeyMode::Toggle, false),
        (KeyMode::Hold, 1, KeyMode::Stop, false),
        (KeyMode::Hold, 1, KeyMode::Stop, true),
    ];
    LocalSet::new()
        .run_until(async {
            for (mode, row, ends, comes_up) in cases {
                let label = format!("{mode:?} ended by {ends:?}, key up after it: {comes_up}");
                let (mut rig, engine, frames) = Rig::new("{}");
                let start = bind(Action::Dictate, mode, "F9");
                let end = bind(Action::Dictate, ends, "F7");
                let task = capture_in(engine, frames, WakeTrigger::Key, None);
                settle().await;
                rig.press_row(0, &start).await;
                rig.at(600).await;
                let before: Vec<Frame> = (3..8).map(voiced).collect();
                for frame in &before {
                    rig.feed.send(*frame);
                }
                rig.press_row(row, &end).await;
                for id in 8..13 {
                    rig.feed.send(voiced(id));
                }
                if comes_up {
                    rig.key.key(0, &start, false);
                }
                settle().await;
                rig.at(1000).await;
                rig.server.ready();
                settle().await;
                let mut expected = tags(&before);
                expected.extend([0; 10]);
                assert_eq!(tags(&rig.sent()), expected, "{label}: frames sent");
                rig.partial("hello world").await;
                rig.at(1500).await;
                assert_eq!(
                    finished(task).await,
                    accepted(CaptureRoute::Paste, "hello world"),
                    "{label}"
                );
                assert_eq!(rig.notices(), Vec::<String>::new(), "{label}");
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_stop_key_with_nothing_running_is_refused_visibly_and_the_next_key_still_starts() {
    LocalSet::new()
        .run_until(async {
            let (mut rig, engine, frames) = Rig::new("{}");
            let stop = bind(Action::Dictate, KeyMode::Stop, "F7");
            let toggle = bind(Action::Dictate, KeyMode::Toggle, "F9");
            let task = capture_in(engine, frames, WakeTrigger::Key, None);
            settle().await;
            rig.press_row(0, &stop).await;
            rig.press_row(1, &toggle).await;
            assert!(
                rig.notices()
                    .contains(&Refusal::NothingToStop.notice().to_owned()),
                "{:?}",
                rig.notices()
            );
            rig.server.ready();
            settle().await;
            rig.at(230).await;
            rig.say(300, Say::Final("hello")).await;
            rig.press_row(1, &toggle).await;
            rig.at(700).await;
            assert_eq!(finished(task).await, accepted(CaptureRoute::Paste, "hello"));
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_start_key_pressed_while_a_capture_runs_is_refused_visibly_and_the_capture_goes_on() {
    LocalSet::new()
        .run_until(async {
            let (mut rig, engine, frames) = Rig::new("{}");
            let toggle = bind(Action::Dictate, KeyMode::Toggle, "F9");
            let start = bind(Action::Write, KeyMode::Start, "F7");
            let paste_last = bind(Action::PasteLast, KeyMode::Start, "F8");
            let task = capture_in(engine, frames, WakeTrigger::Key, None);
            settle().await;
            rig.press_row(0, &toggle).await;
            rig.server.ready();
            settle().await;
            rig.at(230).await;
            rig.say(300, Say::Final("hello")).await;
            rig.press_row(1, &start).await;
            rig.press_row(2, &paste_last).await;
            assert_eq!(
                rig.notices()
                    .iter()
                    .filter(|notice| *notice == Refusal::Capturing.notice())
                    .count(),
                2,
                "each press is refused once: {:?}",
                rig.notices()
            );
            assert!(
                !task.is_finished(),
                "a refused Start leaves the capture running"
            );
            rig.press_row(0, &toggle).await;
            rig.at(700).await;
            assert_eq!(finished(task).await, accepted(CaptureRoute::Paste, "hello"));
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_toggle_that_waited_to_be_told_from_a_chord_keeps_the_words_said_meanwhile() {
    LocalSet::new()
        .run_until(async {
            let (mut rig, engine, frames) = Rig::new("{}");
            let toggle = bind(Action::Dictate, KeyMode::Toggle, "AltRight");
            let task = capture_in(engine, frames, WakeTrigger::Key, None);
            settle().await;
            let wait = rig.key.press_alone(0);
            // AltGr is still alone and the user speaks before its wait runs out.
            rig.feed.send(quiet(3));
            settle().await;
            rig.at(120).await;
            rig.key.confirm_alone(0, &toggle, wait);
            settle().await;
            rig.server.ready();
            settle().await;
            rig.at(230).await;
            rig.say(300, Say::Final("hello")).await;
            rig.press_row(0, &toggle).await;
            rig.at(700).await;
            assert_eq!(finished(task).await, accepted(CaptureRoute::Paste, "hello"));
            assert_eq!(
                tags(&rig.sent())[0],
                3,
                "the frame said during the wait came first"
            );
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn copy_audio_only_keeps_frames_inside_the_hold_and_never_opens_recognition() {
    LocalSet::new()
        .run_until(async {
            enum End {
                Release,
                Cancel,
                Tap,
                MicStopped,
            }
            for end in [End::Release, End::Cancel, End::Tap, End::MicStopped] {
                let (rig, mut engine, mut frames) = Rig::new("{}");
                let audio = bind(Action::Audio, KeyMode::Hold, "F8");
                let task = tokio::task::spawn_local(async move {
                    let WakeTrigger::Audio(hold) = engine.listen(&mut frames).await.unwrap() else {
                        panic!("expected an audio hold");
                    };
                    engine.record_audio(&mut frames, hold, true).await
                });
                settle().await;
                rig.feed.send([1; FRAME_SAMPLES]);
                rig.press_row(0, &audio).await;
                rig.feed.send([2; FRAME_SAMPLES]);
                settle().await;
                rig.at(match end {
                    End::Tap => 100,
                    End::MicStopped => 3100,
                    _ => 400,
                })
                .await;
                if !matches!(end, End::MicStopped) {
                    rig.feed.send([3; FRAME_SAMPLES]);
                    if matches!(end, End::Cancel) {
                        rig.handle.cancel();
                    }
                    rig.key.key(0, &audio, false);
                    rig.feed.send([4; FRAME_SAMPLES]);
                }
                let outcome = finished(task).await;
                match end {
                    End::Release => {
                        let AudioHoldOutcome::Released(clip) = outcome else {
                            panic!("expected a released clip, got {outcome:?}");
                        };
                        assert_eq!(
                            clip.samples(),
                            [[2; FRAME_SAMPLES], [3; FRAME_SAMPLES]].concat()
                        );
                    }
                    End::Tap => assert!(matches!(
                        outcome,
                        AudioHoldOutcome::Stopped {
                            clip: None,
                            error: CaptureError::HoldTooShort
                        }
                    )),
                    End::Cancel => assert!(matches!(outcome, AudioHoldOutcome::Cancelled)),
                    End::MicStopped => {
                        let AudioHoldOutcome::Stopped {
                            clip: Some(clip),
                            error: CaptureError::MicStopped,
                        } = outcome
                        else {
                            panic!("expected a stopped clip with MicStopped, got {outcome:?}");
                        };
                        assert_eq!(
                            clip.samples(),
                            [2; FRAME_SAMPLES],
                            "the audio recorded before the microphone went silent is kept"
                        );
                    }
                }
                assert_eq!(rig.server.calls(), []);
                assert_eq!(rig.state(), EngineState::Listening);
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn an_audio_hold_at_the_time_limit_keeps_the_recording() {
    LocalSet::new()
        .run_until(async {
            let (rig, mut engine, mut frames) = Rig::new(r#"{"capture_limits": {"max": 60}}"#);
            let audio = bind(Action::Audio, KeyMode::Hold, "F8");
            let task = tokio::task::spawn_local(async move {
                let WakeTrigger::Audio(hold) = engine.listen(&mut frames).await.unwrap() else {
                    panic!("expected an audio hold");
                };
                engine.record_audio(&mut frames, hold, true).await
            });
            settle().await;
            rig.press_row(0, &audio).await;
            rig.feed.send([2; FRAME_SAMPLES]);
            settle().await;
            rig.feed.send([3; FRAME_SAMPLES]);
            settle().await;
            rig.at(60_000).await;
            let outcome = finished(task).await;
            let AudioHoldOutcome::Stopped {
                clip: Some(clip),
                error: CaptureError::TooLong(limit),
            } = outcome
            else {
                panic!("expected a stopped clip with TooLong, got {outcome:?}");
            };
            assert_eq!(limit, Duration::from_secs(60));
            assert_eq!(
                clip.samples(),
                [[2; FRAME_SAMPLES], [3; FRAME_SAMPLES]].concat(),
                "the audio recorded before the limit is kept"
            );
            assert_eq!(rig.server.calls(), []);
            assert_eq!(rig.state(), EngineState::Listening);
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn an_audio_hold_with_a_lost_microphone_keeps_the_recording() {
    LocalSet::new()
        .run_until(async {
            for released in [false, true] {
                let (rig, mut engine, mut frames) = Rig::new("{}");
                let audio = bind(Action::Audio, KeyMode::Hold, "F8");
                let task = tokio::task::spawn_local(async move {
                    let WakeTrigger::Audio(hold) = engine.listen(&mut frames).await.unwrap() else {
                        panic!("expected an audio hold");
                    };
                    engine.record_audio(&mut frames, hold, true).await
                });
                settle().await;
                rig.press_row(0, &audio).await;
                rig.feed.send([2; FRAME_SAMPLES]);
                settle().await;
                rig.feed.send([3; FRAME_SAMPLES]);
                rig.feed.fail(AudioError::DeviceLost);
                if released {
                    // The engine sees the release before it reads the last frame and the loss.
                    rig.key.key(0, &audio, false);
                }
                let outcome = finished(task).await;
                let AudioHoldOutcome::Stopped {
                    clip: Some(clip),
                    error: CaptureError::Audio(AudioError::DeviceLost),
                } = outcome
                else {
                    panic!("expected a stopped clip with DeviceLost, got {outcome:?}");
                };
                assert_eq!(
                    clip.samples(),
                    [[2; FRAME_SAMPLES], [3; FRAME_SAMPLES]].concat(),
                    "released {released}: the audio recorded before the microphone was lost is kept"
                );
                assert_eq!(rig.server.calls(), []);
                assert_eq!(rig.state(), EngineState::Listening);
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn an_audio_hold_that_fails_before_any_audio_arrived_keeps_no_clip() {
    LocalSet::new()
        .run_until(async {
            for fail in [
                Some(AudioError::DeviceLost),
                None, // the silence timeout with no frames at all
            ] {
                let (rig, mut engine, mut frames) = Rig::new("{}");
                let audio = bind(Action::Audio, KeyMode::Hold, "F8");
                let task = tokio::task::spawn_local(async move {
                    let WakeTrigger::Audio(hold) = engine.listen(&mut frames).await.unwrap() else {
                        panic!("expected an audio hold");
                    };
                    engine.record_audio(&mut frames, hold, true).await
                });
                settle().await;
                rig.press_row(0, &audio).await;
                settle().await;
                match fail {
                    Some(error) => rig.feed.fail(error),
                    None => rig.at(3100).await,
                }
                settle().await;
                let outcome = finished(task).await;
                assert!(
                    matches!(outcome, AudioHoldOutcome::Stopped { clip: None, .. }),
                    "no audio arrived, so no clip is kept: {outcome:?}"
                );
                assert_eq!(rig.server.calls(), []);
                assert_eq!(rig.state(), EngineState::Listening);
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn control_only_hears_between_taps_and_only_cancel_is_an_ending() {
    use thalvi_desktop::control::{CommandCapture, command_input};
    enum End {
        Final,
        AlreadyListening,
        Cancel,
        Partial,
        Behind,
    }
    LocalSet::new()
        .run_until(async {
            for ending in [
                End::Final,
                End::AlreadyListening,
                End::Cancel,
                End::Partial,
                End::Behind,
            ] {
                let (mut rig, mut engine, mut frames) = Rig::new("{}");
                rig.feed.send(quiet(81));
                let (end, input) = command_input();
                rig.feed.send(quiet(84));
                if matches!(ending, End::AlreadyListening) {
                    // The listener can consume the first command frame before the runner sees the tap.
                    tokio::select! {
                        biased;
                        result = engine.listen(&mut frames) => panic!("listener ended: {result:?}"),
                        () = std::future::ready(()) => {}
                    }
                }
                let task = tokio::task::spawn_local(async move {
                    let outcome = engine.capture_control(&mut frames, input).await;
                    engine.finish().await;
                    outcome
                });
                settle().await;
                rig.server.ready();
                settle().await;
                rig.at(230).await;
                if matches!(ending, End::Partial | End::Behind) {
                    rig.say(300, Say::Final("play One on Spotify")).await;
                    if matches!(ending, End::Partial) {
                        rig.say(340, Say::Partial("no, play Two")).await;
                    } else {
                        rig.server.behind(true);
                    }
                    end.set(false);
                    let outcome = finished(task).await;
                    assert!(
                        matches!(
                            outcome,
                            CommandCapture::Failed(CaptureError::Recognizer(_), _)
                        ),
                        "{outcome:?}"
                    );
                    continue;
                }
                rig.say(300, Say::Final("open example.org")).await;
                rig.say(340, Say::Final("submit")).await;
                if matches!(ending, End::Cancel) {
                    rig.say(380, Say::Final("never mind")).await;
                    assert!(matches!(finished(task).await, CommandCapture::Cancelled(_)));
                } else {
                    rig.feed.send(quiet(82));
                    end.set(false);
                    rig.feed.send(quiet(83));
                    rig.say(390, Say::Final("do that")).await;
                    assert_eq!(
                        finished(task).await,
                        CommandCapture::Settled("open example.org submit do that".into())
                    );
                    let audio = tags(&rig.sent());
                    assert_eq!(audio.first(), Some(&84), "{audio:?}");
                    assert!(
                        audio.contains(&82) && !audio.contains(&81) && !audio.contains(&83),
                        "{audio:?}"
                    );
                }
            }
        })
        .await;
}
