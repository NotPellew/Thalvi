//! The capture's time limits, listening for the wake word, plain delivery and the published state.

use std::time::Duration;

use thalvi_desktop::audio::AudioError;
use thalvi_desktop::capture::CaptureRoute;
use thalvi_desktop::cues::Cue;
use thalvi_desktop::engine::{
    CaptureError, CaptureOutcome, EndingListener, EngineState, ListenError, WakeTrigger,
};
use thalvi_desktop::recognizer::FakeCall;
use tokio::task::LocalSet;

use super::*;

/// Milliseconds after the wake word at which the capture opens; the five-minute cap counts from here.
const CAPTURE_OPENS: u64 = 230;

#[tokio::test(start_paused = true)]
async fn a_capture_that_keeps_hearing_words_is_stopped_after_five_minutes_and_keeps_its_text() {
    LocalSet::new()
        .run_until(async {
            let (mut rig, engine, frames) = Rig::new("{}");
            let task = capture_task(engine, frames);
            rig.open().await;
            let words: Vec<String> = (1..=9).map(|n| format!("word{n}")).collect();
            for (n, word) in (1..).zip(&words) {
                rig.feed_until(n * 30_000, Kind::Quiet).await;
                rig.finals(word).await;
            }
            rig.feed_until(CAPTURE_OPENS + 299_920, Kind::Quiet).await;
            assert!(!task.is_finished(), "words keep the idle limit away");
            assert_eq!(rig.started(Cue::Error).len(), 0);

            rig.at(CAPTURE_OPENS + 300_000).await;
            assert_eq!(rig.started(Cue::Error), [CAPTURE_OPENS + 300_000]);
            assert_eq!(
                finished(task).await,
                CaptureOutcome::Failed {
                    error: CaptureError::TooLong(Duration::from_secs(300)),
                    recoverable_text: Some(words.join(" "))
                }
            );
            assert_eq!(
                CaptureError::TooLong(Duration::from_secs(300)).to_string(),
                "Capture stopped after 5 minutes without an ending."
            );
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn an_ending_still_pending_when_the_five_minutes_pass_is_not_delivered() {
    LocalSet::new()
        .run_until(async {
            let (mut rig, engine, frames) = Rig::new("{}");
            let task = capture_task(engine, frames);
            rig.open().await;
            for n in 1..=5 {
                rig.feed_until(n * 50_000, Kind::Quiet).await;
                rig.finals("more").await;
            }
            rig.feed_until(299_000, Kind::Voice).await;
            rig.finals("Almost done submit").await;
            rig.show_live_submit().await;
            rig.feed_until(CAPTURE_OPENS + 299_920, Kind::Voice).await;
            assert!(!task.is_finished(), "speech keeps the countdown waiting");

            rig.at(CAPTURE_OPENS + 300_000).await;
            assert_eq!(
                finished(task).await,
                CaptureOutcome::Failed {
                    error: CaptureError::TooLong(Duration::from_secs(300)),
                    recoverable_text: Some("more more more more more Almost done".to_owned())
                }
            );
            assert_eq!(rig.started(Cue::Accepted).len(), 0);
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn configured_capture_limits_replace_the_defaults() {
    LocalSet::new()
        .run_until(async {
            let config = r#"{"capture_limits": {"idle": 20, "max": 90}}"#;

            let (mut rig, engine, frames) = Rig::new(config);
            let task = capture_task(engine, frames);
            rig.open().await;
            rig.feed_until(10_000, Kind::Quiet).await;
            rig.finals("Hello").await;
            rig.feed_until(29_920, Kind::Quiet).await;
            assert!(!task.is_finished());
            rig.at(30_000).await;
            let idle = CaptureError::NoEnding {
                idle: Duration::from_secs(20),
                listener: EndingListener::Other,
            };
            assert_eq!(idle.to_string(), "Didn't hear an ending for 20 seconds.");
            assert_eq!(
                finished(task).await,
                CaptureOutcome::Failed {
                    error: idle,
                    recoverable_text: Some("Hello".to_owned())
                }
            );

            let (mut rig, engine, frames) = Rig::new(config);
            let task = capture_task(engine, frames);
            rig.open().await;
            for n in 1..=5 {
                rig.feed_until(n * 15_000, Kind::Quiet).await;
                rig.finals("more").await;
            }
            rig.feed_until(CAPTURE_OPENS + 89_920, Kind::Quiet).await;
            assert!(!task.is_finished());
            rig.at(CAPTURE_OPENS + 90_000).await;
            let long = CaptureError::TooLong(Duration::from_secs(90));
            assert_eq!(
                long.to_string(),
                "Capture stopped after 90 seconds without an ending."
            );
            assert_eq!(
                finished(task).await,
                CaptureOutcome::Failed {
                    error: long,
                    recoverable_text: Some("more more more more more".to_owned())
                }
            );
        })
        .await;
}

#[test]
fn the_time_notices_read_whole_minutes_as_minutes_and_the_rest_as_seconds() {
    for (seconds, words) in [
        (0, "0 seconds"),
        (10, "10 seconds"),
        (60, "1 minute"),
        (90, "90 seconds"),
        (120, "2 minutes"),
        (600, "10 minutes"),
        (3600, "60 minutes"),
    ] {
        let seconds = Duration::from_secs(seconds);
        assert_eq!(
            CaptureError::NoWords(seconds).to_string(),
            format!("No words heard for {words}.")
        );
        assert_eq!(
            CaptureError::NoEnding {
                idle: seconds,
                listener: EndingListener::Other,
            }
            .to_string(),
            format!("Didn't hear an ending for {words}.")
        );
        assert_eq!(
            CaptureError::TooLong(seconds).to_string(),
            format!("Capture stopped after {words} without an ending.")
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_dictation_wake_is_reported_and_closes_the_microphone_gate() {
    LocalSet::new()
        .run_until(async {
            let (rig, mut engine, mut frames) = Rig::new("{}");
            let task = tokio::task::spawn_local(async move { engine.listen(&mut frames).await });
            rig.wake.score_and_detect(0.8, 0.7);
            rig.feed.send(audible(1));
            assert_eq!(finished(task).await.unwrap(), WakeTrigger::Capture);
            assert!(!rig.gate.is_enabled(), "a capture wake closes the gate");
            assert_eq!(rig.notices(), Vec::<String>::new());
            assert_eq!(rig.wake.resets(), 1);
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn listening_stops_with_a_plain_error_when_the_microphone_or_the_wake_model_fails() {
    LocalSet::new()
        .run_until(async {
            for wake_fails in [true, false] {
                let (rig, mut engine, mut frames) = Rig::new("{}");
                let task =
                    tokio::task::spawn_local(async move { engine.listen(&mut frames).await });
                if wake_fails {
                    rig.wake.fail();
                    rig.feed.send(audible(1));
                } else {
                    rig.feed.fail(AudioError::DeviceLost);
                }
                let error = finished(task).await.unwrap_err();
                match (wake_fails, error) {
                    (true, ListenError::Wake(_))
                    | (false, ListenError::Audio(AudioError::DeviceLost)) => {}
                    (_, other) => panic!("{other}"),
                }
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn the_recognizer_text_is_delivered_without_asking_a_configured_chat_model() {
    LocalSet::new()
        .run_until(async {
            let (chat_url, mut asked, _feed) =
                chat(Chat::After(0, says!("merged words paste that"))).await;
            let (mut rig, engine, frames) = Rig::new(&with_writing(&chat_url));
            let task = capture_task(engine, frames);
            say_the_line(&mut rig).await;
            assert_eq!(
                finished(task).await,
                accepted(CaptureRoute::Paste, "live words"),
                "with cleanup off, the recognizer's text is delivered as heard"
            );
            assert!(
                asked.try_recv().is_err(),
                "the chat model must not be asked: cleanup is off"
            );
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn the_state_follows_the_capture() {
    LocalSet::new()
        .run_until(async {
            let (mut rig, engine, frames) = Rig::new("{}");
            assert_eq!(rig.state(), EngineState::Listening);
            let task = capture_task(engine, frames);
            rig.wake_word().await;
            assert_eq!(rig.state(), EngineState::StartingCapture);
            rig.server.ready();
            rig.at(230).await;
            let capturing = |committed: &str, partial: Option<&str>| EngineState::Capturing {
                committed: committed.to_owned(),
                partial: partial.map(str::to_owned),
                notice: None,
            };
            assert_eq!(rig.state(), capturing("", None));

            rig.feed_until(880, Kind::Quiet).await;
            rig.feed_until(1000, Kind::Voice).await;
            rig.partial("Hello").await;
            assert_eq!(rig.state(), capturing("", Some("Hello")));
            rig.finals("Hello paste that").await;
            let pending = |waiting_for_quiet| EngineState::PendingEnding {
                route: CaptureRoute::Paste,
                text: "Hello".to_owned(),
                waiting_for_quiet,
                preview: None,
            };
            assert_eq!(rig.state(), pending(true), "still speaking");
            rig.feed_until(1760, Kind::Voice).await;
            assert_eq!(rig.state(), pending(true));
            // The detector keeps judging speech for two frames after the voice stops.
            rig.feed_until(1920, Kind::Quiet).await;
            assert_eq!(rig.state(), pending(true));
            rig.feed_until(2000, Kind::Quiet).await;
            assert_eq!(rig.state(), pending(false), "the pause has begun");

            rig.partial("and more").await;
            assert_eq!(rig.state(), capturing("Hello paste that", Some("and more")));
            rig.handle.cancel();
            assert_eq!(
                finished(task).await,
                CaptureOutcome::Cancelled {
                    dictated: Some("Hello paste that".to_owned())
                }
            );
            assert_eq!(rig.state(), EngineState::Listening);
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn the_capture_limits_still_end_a_capture_whose_recognizer_stopped_taking_audio() {
    LocalSet::new()
        .run_until(async {
            // Words at 5 s, then the server stops reading: idle 10 s ends it at 15 s, long
            // before the 60 s maximum. Without words the maximum is the only limit that can fire.
            for (name, limit, words, at, error) in [
                (
                    "idle",
                    r#"{"idle": 10, "max": 600}"#,
                    true,
                    15_000,
                    CaptureError::NoEnding {
                        idle: Duration::from_secs(10),
                        listener: EndingListener::Other,
                    },
                ),
                (
                    "idle without words",
                    r#"{"idle": 10, "max": 600}"#,
                    false,
                    CAPTURE_OPENS + 10_000,
                    CaptureError::NoWords(Duration::from_secs(10)),
                ),
                (
                    "max",
                    r#"{"idle": 600, "max": 60}"#,
                    false,
                    CAPTURE_OPENS + 60_000,
                    CaptureError::TooLong(Duration::from_secs(60)),
                ),
            ] {
                let (mut rig, engine, frames) =
                    Rig::new(&format!(r#"{{"capture_limits": {limit}}}"#));
                let task = capture_task(engine, frames);
                rig.open().await;
                rig.feed_until(5_000, Kind::Quiet).await;
                if words {
                    rig.finals("Hello").await;
                }
                rig.server.stall_sends();
                rig.feed_until(5_160, Kind::Quiet).await;
                rig.at(at - 1).await;
                assert!(!task.is_finished(), "{name}: not before the limit");
                rig.at(at).await;
                assert_eq!(
                    finished(task).await,
                    CaptureOutcome::Failed {
                        error,
                        recoverable_text: words.then(|| "Hello".to_owned())
                    },
                    "{name}"
                );
                assert_eq!(rig.started(Cue::Error), [at], "{name}");
                assert_eq!(rig.server.calls().last(), Some(&FakeCall::Cancel), "{name}");
                assert!(rig.gate.is_enabled(), "{name}");
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_long_buffered_hold_is_not_cut_off_as_idle() {
    LocalSet::new()
        .run_until(async {
            let (mut rig, engine, frames) = Rig::new("{}");
            rig.server.buffer_audio();
            let task = hold_task(engine, frames);
            rig.hold().await;
            rig.feed_until(61_000, Kind::Voice).await;
            rig.release(61_100).await;
            rig.finals("a long dictation").await;
            let got = finished(task).await;
            assert!(matches!(got, CaptureOutcome::Accepted(_)), "{got:?}");
        })
        .await;
}
