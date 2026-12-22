//! Microphone and recognizer failures, the drain after them, and cancelling.

use std::time::Duration;

use cpal::ErrorKind;
use thalvi_desktop::audio::AudioError;
use thalvi_desktop::capture::CaptureRoute;
use thalvi_desktop::cues::Cue;
use thalvi_desktop::engine::fakes::CueLog;
use thalvi_desktop::engine::{CaptureError, CaptureOutcome, EndingListener, EngineState};
use thalvi_desktop::metrics::Recorder;
use thalvi_desktop::recognizer::{FakeCall, RecognizerError, RecognizerEvent, SpeechSource};
use tokio::task::{JoinHandle, LocalSet};

use super::*;

#[tokio::test(start_paused = true)]
async fn cancelling_from_outside_stops_whatever_the_capture_is_doing() {
    #[derive(Clone, Copy)]
    enum Moment {
        Starting,
        Countdown,
        BufferedSubmit,
        AcceptedCue,
    }
    LocalSet::new()
        .run_until(async {
            for moment in [
                Moment::Starting,
                Moment::Countdown,
                Moment::BufferedSubmit,
                Moment::AcceptedCue,
            ] {
                let (mut rig, engine, frames) = Rig::new(SLOW_PASTE);
                if matches!(moment, Moment::BufferedSubmit) {
                    rig.server.buffer_audio();
                }
                let task = capture_task(engine, frames);
                match moment {
                    Moment::Starting => {
                        rig.wake_word().await;
                        rig.at(100).await;
                    }
                    Moment::BufferedSubmit => {
                        rig.open().await;
                        rig.feed_until(1200, Kind::Voice).await;
                        rig.feed_until(5200, Kind::Quiet).await;
                        rig.finals("Hello submit").await;
                        rig.confirm_submit("Hello").await;
                        rig.feed_until(6300, Kind::Quiet).await;
                    }
                    Moment::Countdown | Moment::AcceptedCue => {
                        rig.open().await;
                        rig.feed_until(1000, Kind::Quiet).await;
                        rig.finals("Hello paste that").await;
                        let until = if matches!(moment, Moment::Countdown) {
                            2200
                        } else {
                            3550
                        };
                        rig.feed_until(until, Kind::Quiet).await;
                    }
                }
                rig.handle.cancel();
                assert_eq!(
                    finished(task).await,
                    match moment {
                        Moment::AcceptedCue => accepted(CaptureRoute::Paste, "Hello"),
                        _ => CaptureOutcome::Cancelled {
                            dictated: (!matches!(moment, Moment::Starting))
                                .then(|| "Hello".to_owned()),
                        },
                    }
                );
                let log = rig.cue_log();
                match moment {
                    Moment::Starting => {
                        assert_eq!(log.last(), Some(&(100, CueLog::Cut(Cue::Wake))));
                        assert_eq!(rig.server.calls().len(), 0);
                    }
                    Moment::Countdown | Moment::BufferedSubmit => {
                        assert_eq!(rig.started(Cue::Accepted).len(), 0);
                        assert_eq!(rig.server.calls().last(), Some(&FakeCall::Cancel));
                    }
                    Moment::AcceptedCue => {
                        assert_eq!(log.last(), Some(&(3550, CueLog::Cut(Cue::Accepted))));
                        assert_eq!(rig.server.calls().last(), Some(&FakeCall::Close));
                    }
                }
                assert!(rig.gate.is_enabled());
                assert_eq!(rig.state(), EngineState::Listening);
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_cancel_while_listening_does_not_cancel_the_next_capture() {
    LocalSet::new()
        .run_until(async {
            let (mut rig, engine, frames) = Rig::new("{}");
            let task = capture_task(engine, frames);
            rig.handle.cancel();
            settle().await;
            rig.open().await;
            rig.feed_until(1000, Kind::Quiet).await;
            rig.finals("Hello paste that").await;
            rig.feed_until(3500, Kind::Quiet).await;
            assert_eq!(finished(task).await, accepted(CaptureRoute::Paste, "Hello"));
        })
        .await;
}

#[derive(Clone, Copy)]
enum Fault {
    RecognizerDrops,
    MicDies,
    MicGoesSilent,
    CannotConnect,
    NeverReady,
    WakeCueTooLong,
    Full,
}

const DISCONNECTED: &str = "Speech recognition disconnected. Nothing was delivered.";

/// Drives the capture on `rig` into `fault`, the way a real failure would arrive.
async fn inflict(rig: &mut Rig, task: &JoinHandle<CaptureOutcome>, fault: Fault) {
    match fault {
        Fault::CannotConnect => {
            rig.wake_word().await;
            rig.server
                .fail("Thalvi could not reach speech recognition.");
        }
        Fault::NeverReady => {
            rig.wake_word().await;
            rig.at(7999).await;
            assert!(!task.is_finished(), "still waiting for 8 s");
            rig.at(8000).await;
        }
        Fault::WakeCueTooLong => {
            rig.cues.set_length(Cue::Wake, ms(9000));
            rig.wake_word().await;
            rig.server.ready();
            rig.at(7999).await;
            assert!(!task.is_finished());
            rig.at(8000).await;
            assert!(rig.cue_log().contains(&(8000, CueLog::Cut(Cue::Wake))));
        }
        Fault::RecognizerDrops | Fault::MicDies | Fault::Full => {
            rig.open().await;
            rig.feed_until(1000, Kind::Quiet).await;
            let first = if matches!(fault, Fault::Full) {
                "x".repeat(19_990)
            } else {
                "Saved paragraph".to_owned()
            };
            rig.finals(&first).await;
            rig.at(1100).await;
            match fault {
                Fault::RecognizerDrops => rig.server.emit(Err(RecognizerError::said(DISCONNECTED))),
                Fault::MicDies => rig.feed.fail(AudioError::DeviceLost),
                _ => rig.finals(&"y".repeat(20)).await,
            }
        }
        Fault::MicGoesSilent => {
            rig.open().await;
            rig.feed_until(1000, Kind::Quiet).await;
            rig.finals("Hello paste that").await;
            rig.at(1100).await;
            rig.at(1349).await;
            assert!(!task.is_finished(), "250 ms after the cue ended");
            rig.at(1350).await;
        }
    }
    settle().await;
}

#[tokio::test(start_paused = true)]
async fn a_failed_capture_says_what_happened_keeps_the_text_and_returns_to_listening() {
    let saved = Some("Saved paragraph".to_owned());
    let recognizer = |message: &str| CaptureError::Recognizer(RecognizerError::said(message));
    let not_ready = || CaptureError::NotReady {
        waited: Duration::from_secs(8),
        speech: SpeechSource::direct("Realtime speech server", "ws://127.0.0.1:8080".to_owned()),
    };
    // Fault, the error, the text kept, when the error cue plays, and whether a stream was open.
    let cases = [
        (
            Fault::RecognizerDrops,
            recognizer(DISCONNECTED),
            saved.clone(),
            1100,
            true,
        ),
        (
            Fault::MicDies,
            CaptureError::Audio(AudioError::DeviceLost),
            saved,
            1350,
            true,
        ),
        (
            Fault::MicGoesSilent,
            CaptureError::MicStopped,
            Some("Hello".to_owned()),
            1350,
            true,
        ),
        (
            Fault::CannotConnect,
            recognizer("Thalvi could not reach speech recognition."),
            None,
            0,
            false,
        ),
        (Fault::NeverReady, not_ready(), None, 8000, false),
        (Fault::WakeCueTooLong, not_ready(), None, 8000, true),
        (
            Fault::Full,
            CaptureError::Full(thalvi_desktop::capture::CaptureFullError),
            Some("x".repeat(19_990)),
            1100,
            true,
        ),
    ];
    LocalSet::new()
        .run_until(async {
            for (fault, error, recoverable_text, error_cue_at, had_stream) in cases {
                let (mut rig, engine, frames) =
                    Rig::new(
                    r#"{"stt":{"entries":[{"kind":"realtime","id":"s","name":"Realtime speech server","active":true,"address":"ws://127.0.0.1:8080","model":"m"}]}}"#,
                );
                let task = capture_task(engine, frames);
                inflict(&mut rig, &task, fault).await;
                assert_eq!(
                    finished(task).await,
                    CaptureOutcome::Failed {
                        error: error.clone(),
                        recoverable_text
                    },
                    "{error}"
                );
                assert_eq!(rig.started(Cue::Error), [error_cue_at], "{error}");
                assert_eq!(
                    rig.server.calls().last() == Some(&FakeCall::Cancel),
                    had_stream,
                    "{error}"
                );
                assert!(rig.gate.is_enabled(), "{error}");
                assert_eq!(rig.state(), EngineState::Listening, "{error}");
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_returning_microphone_can_replace_the_output_of_the_next_cue() {
    LocalSet::new()
        .run_until(async {
            let (rig, engine, _frames) = Rig::new("{}");
            engine.renew_cues();
            assert_eq!(rig.cue_log(), [(0, CueLog::Renewed)]);
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_microphone_failure_drains_the_last_frames_and_keeps_the_words_still_in_flight() {
    let cases = [
        (AudioError::DeviceLost, true),
        (AudioError::DeviceChanged, true),
        (
            AudioError::StreamFailed(ErrorKind::BackendError.into()),
            true,
        ),
        (AudioError::Dropped, true),
        (AudioError::Stalled, true),
        (AudioError::Closed, false),
    ];
    LocalSet::new()
        .run_until(async {
            for (error, interrupts) in cases {
                let dir = record_dir("mic-drain");
                let recorder = Recorder::in_dir(METRICS_ONLY, &dir).unwrap();
                let (mut rig, engine, frames) = Rig::recording("{}", recorder);
                let task = capture_task(engine, frames);
                rig.open().await;
                rig.feed_until(1000, Kind::Quiet).await;
                rig.finals("Saved paragraph").await;
                rig.at(1040).await;
                rig.feed.send(quiet(901));
                rig.feed.send(quiet(902));
                rig.feed.fail(error.clone());
                settle().await;
                assert_eq!(
                    rig.server.input_ended_calls(),
                    u64::from(interrupts),
                    "{error}: only an interrupting failure ends the recognizer's input"
                );
                if interrupts {
                    assert!(
                        rig.sent()
                            .windows(2)
                            .any(|pair| pair == [quiet(901), quiet(902)]),
                        "{error}: the audio queued before the failure reached the recognizer"
                    );
                    rig.finals("and more").await;
                }
                assert_eq!(
                    finished(task).await,
                    CaptureOutcome::Failed {
                        error: CaptureError::Audio(error.clone()),
                        recoverable_text: Some(
                            if interrupts {
                                "Saved paragraph and more"
                            } else {
                                "Saved paragraph"
                            }
                            .to_owned()
                        ),
                    },
                    "{error}"
                );
                let waited = read_lines(&dir.join("metrics.jsonl"))
                    .into_iter()
                    .find(|line| line["event"] == "desktop_interrupted_wait");
                if interrupts {
                    let waited = waited.expect("{error}: the drain wait is recorded");
                    assert_eq!(waited["outcome"], "final", "{error}");
                    assert_eq!(
                        waited["duration_ms"], 0.0,
                        "{error}: the final came at once"
                    );
                } else {
                    assert!(waited.is_none(), "{error}: a pause is not an interruption");
                }
                let _ = std::fs::remove_dir_all(&dir);
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn cancelling_while_a_failed_capture_drains_keeps_the_text_and_copies_nothing() {
    LocalSet::new()
        .run_until(async {
            for buffered in [false, true] {
                let (mut rig, engine, frames) = Rig::new("{}");
                let input = if buffered {
                    rig.server.buffer_audio();
                    Kind::Voice
                } else {
                    Kind::Quiet
                };
                let task = capture_task(engine, frames);
                rig.open().await;
                rig.feed_until(1000, input).await;
                rig.finals("Saved paragraph").await;
                rig.at(1040).await;
                rig.feed.fail(AudioError::DeviceLost);
                settle().await;
                if buffered {
                    assert!(rig.server.calls().contains(&FakeCall::FinishAudio));
                } else {
                    assert_eq!(rig.server.input_ended_calls(), 1);
                }
                rig.handle.cancel();
                rig.finals("and more").await;
                assert_eq!(
                    finished(task).await,
                    CaptureOutcome::Cancelled {
                        dictated: Some("Saved paragraph".to_owned())
                    },
                    "words arriving after the cancel are not kept (buffered={buffered})"
                );
                assert_eq!(rig.started(Cue::Accepted).len(), 0);
                assert_eq!(rig.server.calls().last(), Some(&FakeCall::Cancel));
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn an_interrupted_streaming_capture_uses_the_release_wait_rules() {
    LocalSet::new()
        .run_until(async {
            // A decoder that re-hears the end gets 400 ms, not 250.
            let (mut rig, engine, frames) = Rig::new("{}");
            rig.server.release_limit(ms(400));
            let task = capture_task(engine, frames);
            rig.open().await;
            rig.feed_until(1000, Kind::Quiet).await;
            rig.finals("Saved").await;
            rig.at(1040).await;
            rig.feed.fail(AudioError::DeviceLost);
            settle().await;
            rig.at(1289).await;
            assert!(!task.is_finished(), "250 ms is not this decoder's wait");
            rig.finals("last words").await;
            assert_eq!(
                finished(task).await,
                CaptureOutcome::Failed {
                    error: CaptureError::Audio(AudioError::DeviceLost),
                    recoverable_text: Some("Saved last words".to_owned()),
                }
            );

            // A recognizer behind at the failure keeps waiting; a final for part of the audio is
            // kept as words but does not end the capture, and the 15 s ceiling still applies.
            let dir = record_dir("mic-drain-behind");
            let recorder = Recorder::in_dir(METRICS_ONLY, &dir).unwrap();
            let (mut rig, engine, frames) = Rig::recording("{}", recorder);
            rig.server.behind(true);
            let task = capture_task(engine, frames);
            rig.open().await;
            rig.feed_until(1000, Kind::Voice).await;
            rig.finals("Saved").await;
            rig.at(1040).await;
            rig.feed.fail(AudioError::DeviceLost);
            settle().await;
            rig.at(1290).await;
            assert!(
                !task.is_finished(),
                "a behind recognizer outlives the 250 ms wait"
            );
            rig.finals("partial stretch").await;
            assert!(
                !task.is_finished(),
                "one stretch's final is not the capture's last word"
            );
            rig.server.behind(false);
            rig.at(1300).await;
            rig.finals("last words").await;
            assert_eq!(
                finished(task).await,
                CaptureOutcome::Failed {
                    error: CaptureError::Audio(AudioError::DeviceLost),
                    recoverable_text: Some("Saved partial stretch last words".to_owned()),
                }
            );
            let waited = read_lines(&dir.join("metrics.jsonl"))
                .into_iter()
                .find(|line| line["event"] == "desktop_interrupted_wait")
                .expect("the behind wait is recorded");
            assert_eq!(waited["outcome"], "final", "{waited}");
            assert_eq!(waited["duration_ms"], 260.0, "{waited}");

            // With no answer at all, the wait stops at the 15 s ceiling.
            let recorder = Recorder::in_dir(METRICS_ONLY, &dir).unwrap();
            let (mut rig, engine, frames) = Rig::recording("{}", recorder);
            rig.server.behind(true);
            let task = capture_task(engine, frames);
            rig.open().await;
            rig.feed_until(1000, Kind::Voice).await;
            rig.finals("Saved").await;
            rig.at(1040).await;
            rig.feed.fail(AudioError::DeviceLost);
            settle().await;
            rig.at(16_039).await;
            assert!(!task.is_finished(), "the recognizer is still behind");
            assert_eq!(
                finished(task).await,
                CaptureOutcome::Failed {
                    error: CaptureError::Audio(AudioError::DeviceLost),
                    recoverable_text: Some("Saved".to_owned()),
                }
            );
            assert_eq!(
                rig.started(Cue::Error),
                [16_040],
                "the 15 s ceiling ended it"
            );
            let bounded = read_lines(&dir.join("metrics.jsonl"))
                .into_iter()
                .rfind(|line| line["event"] == "desktop_interrupted_wait")
                .expect("the bounded wait is recorded");
            assert_eq!(bounded["outcome"], "bound", "{bounded}");
            assert_eq!(bounded["duration_ms"], 15_000.0, "{bounded}");
            let _ = std::fs::remove_dir_all(&dir);
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn an_interrupted_buffered_capture_ends_input_only_with_voice() {
    LocalSet::new()
        .run_until(async {
            // A buffered recognizer is told by finish_audio, and its own final wait applies.
            let (mut rig, engine, frames) = Rig::new("{}");
            rig.server.buffer_audio();
            rig.server.final_wait(ms(500));
            let task = capture_task(engine, frames);
            rig.open().await;
            rig.feed_until(1000, Kind::Voice).await;
            rig.finals("Saved").await;
            rig.at(1040).await;
            rig.feed.fail(AudioError::DeviceLost);
            settle().await;
            assert!(
                rig.server.calls().contains(&FakeCall::FinishAudio),
                "a buffering recognizer is given its audio before the wait"
            );
            rig.at(1490).await;
            assert!(
                !task.is_finished(),
                "the buffered final has its own 500 ms wait"
            );
            rig.finals("last words").await;
            assert_eq!(
                finished(task).await,
                CaptureOutcome::Failed {
                    error: CaptureError::Audio(AudioError::DeviceLost),
                    recoverable_text: Some("Saved last words".to_owned()),
                }
            );

            let (mut rig, engine, frames) = Rig::new("{}");
            rig.server.buffer_audio();
            let task = capture_task(engine, frames);
            rig.open().await;
            rig.feed_until(400, Kind::Quiet).await;
            rig.feed.fail(AudioError::DeviceLost);
            assert_eq!(
                finished(task).await,
                CaptureOutcome::Failed {
                    error: CaptureError::Audio(AudioError::DeviceLost),
                    recoverable_text: None,
                }
            );
            assert!(
                !rig.server.calls().contains(&FakeCall::FinishAudio),
                "an interruption does not upload a clip with no voice"
            );
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn an_interrupted_released_hold_does_not_end_input_again() {
    LocalSet::new()
        .run_until(async {
            // A hold that already ended its input is not ended twice by the failure.
            let (mut rig, engine, frames) = Rig::new("{}");
            let task = hold_task(engine, frames);
            rig.hold().await;
            rig.say(1000, Say::Final("Saved")).await;
            rig.release(1200).await;
            rig.at(1250).await;
            rig.feed.fail(AudioError::DeviceLost);
            settle().await;
            rig.finals("last words").await;
            assert_eq!(
                finished(task).await,
                CaptureOutcome::Failed {
                    error: CaptureError::Audio(AudioError::DeviceLost),
                    recoverable_text: Some("Saved last words".to_owned()),
                }
            );
            assert_eq!(
                rig.server.input_ended_calls(),
                1,
                "the release owns the one ending"
            );
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn an_interrupted_capture_keeps_a_partial_only_while_streaming() {
    LocalSet::new()
        .run_until(async {
            // (buffered, the partial arrives together with the failure, a final arrives after)
            for (buffered, partial_with_failure, final_arrives) in [
                (false, true, false),
                (false, false, false),
                (false, false, true),
                (true, true, false),
            ] {
                let (mut rig, engine, frames) = Rig::new("{}");
                if buffered {
                    rig.server.buffer_audio();
                    rig.server.final_wait(ms(250));
                }
                let task = capture_task(engine, frames);
                rig.open().await;
                rig.feed_until(1000, Kind::Voice).await;
                rig.finals("Saved").await;
                if partial_with_failure {
                    // No settle between the two, so the drive loop takes the event and the
                    // failure in one step and hands the event to the drain.
                    rig.server
                        .emit(Ok(RecognizerEvent::Partial("likely ending submit".to_owned())));
                    rig.feed.fail(AudioError::DeviceLost);
                } else {
                    rig.feed.fail(AudioError::DeviceLost);
                    settle().await;
                    rig.partial("likely ending submit").await;
                }
                settle().await;
                let showed_partial = rig.status_log.states.borrow().iter().any(|state| {
                    matches!(
                        state,
                        EngineState::Capturing { partial, .. }
                            if partial.as_deref() == Some("likely ending submit")
                    )
                });
                assert_eq!(
                    showed_partial,
                    !buffered,
                    "buffered={buffered}, partial_with_failure={partial_with_failure}: only a streaming capture shows the partial"
                );
                if final_arrives {
                    rig.finals("exact ending submit").await;
                }
                let kept = match (buffered, final_arrives) {
                    (true, _) => "Saved",
                    (_, true) => "Saved exact ending submit",
                    _ => "Saved likely ending submit",
                };
                assert_eq!(
                    finished(task).await,
                    CaptureOutcome::Failed {
                        error: CaptureError::Audio(AudioError::DeviceLost),
                        recoverable_text: Some(kept.to_owned()),
                    },
                    "buffered={buffered}, partial_with_failure={partial_with_failure}, final_arrives={final_arrives}"
                );
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn an_ended_event_during_the_interrupted_drain_ends_it_at_once() {
    LocalSet::new()
        .run_until(async {
            let dir = record_dir("mic-drain-ended");
            let recorder = Recorder::in_dir(METRICS_ONLY, &dir).unwrap();
            let (mut rig, engine, frames) = Rig::recording("{}", recorder);
            let task = capture_task(engine, frames);
            rig.open().await;
            rig.feed_until(1000, Kind::Voice).await;
            rig.finals("Saved").await;
            rig.feed.fail(AudioError::DeviceLost);
            settle().await;
            rig.server.emit(Ok(RecognizerEvent::Ended));
            settle().await;
            assert_eq!(
                finished(task).await,
                CaptureOutcome::Failed {
                    error: CaptureError::Audio(AudioError::DeviceLost),
                    recoverable_text: Some("Saved".to_owned()),
                }
            );
            let waited = read_lines(&dir.join("metrics.jsonl"))
                .into_iter()
                .find(|line| line["event"] == "desktop_interrupted_wait")
                .expect("the drain wait is recorded");
            assert_eq!(waited["outcome"], "ended", "{waited}");
            assert!(
                waited["duration_ms"].as_f64().unwrap() < 100.0,
                "the Ended ended the wait at once: {waited}"
            );
            let _ = std::fs::remove_dir_all(&dir);
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_microphone_failure_before_ready_keeps_queued_hold_speech_within_the_connection_bound() {
    for (ready_before_fault, ready_after_fault) in [(true, false), (false, true), (false, false)] {
        LocalSet::new()
            .run_until(async {
                let (mut rig, engine, frames) = Rig::new("{}");
                rig.cues.set_length(Cue::Wake, ms(1000));
                let task = hold_task(engine, frames);
                rig.press().await;
                if ready_before_fault {
                    rig.server.ready();
                    settle().await;
                }
                rig.feed_until(400, Kind::Voice).await;
                let marker = quiet(901);
                rig.feed.send(marker);
                rig.feed.fail(AudioError::DeviceLost);
                settle().await;
                if ready_after_fault {
                    rig.at(500).await;
                    rig.server.ready();
                    settle().await;
                }
                let recoverable_text = if ready_before_fault || ready_after_fault {
                    assert!(
                        rig.sent().contains(&marker),
                        "the hold's queued audio reaches an available session"
                    );
                    rig.finals("held before ready").await;
                    Some("held before ready".to_owned())
                } else {
                    rig.at(7999).await;
                    assert!(
                        !task.is_finished(),
                        "connection gets the existing 8 s bound"
                    );
                    rig.at(8000).await;
                    None
                };
                assert_eq!(
                    finished(task).await,
                    CaptureOutcome::Failed {
                        error: CaptureError::Audio(AudioError::DeviceLost),
                        recoverable_text,
                    }
                );
            })
            .await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_cancel_wins_while_interrupted_audio_waits_for_a_session() {
    LocalSet::new()
        .run_until(async {
            let (mut rig, engine, frames) = Rig::new("{}");
            let task = capture_task(engine, frames);
            rig.wake_word().await;
            rig.at(230).await;
            rig.feed.send(audible(901));
            rig.feed.fail(AudioError::DeviceLost);
            settle().await;
            assert!(
                !task.is_finished(),
                "the capture is still trying to recover audio"
            );
            rig.handle.cancel();
            rig.server.ready();
            assert_eq!(
                finished(task).await,
                CaptureOutcome::Cancelled { dictated: None }
            );
            assert_eq!(rig.server.input_ended_calls(), 0);
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_microphone_failure_at_hold_release_drains_before_the_cutoff() {
    for after_release in [false, true] {
        LocalSet::new()
            .run_until(async {
                let (mut rig, engine, frames) = Rig::new("{}");
                let task = hold_task(engine, frames);
                rig.hold().await;
                rig.feed_until(1000, Kind::Voice).await;
                let before = quiet(901);
                let after = quiet(902);
                rig.feed.send(before);
                rig.key.set(false);
                if after_release {
                    rig.feed.send(after);
                }
                rig.feed.fail(AudioError::DeviceLost);
                settle().await;
                assert!(
                    rig.sent().contains(&before),
                    "the pre-release frame was kept"
                );
                assert!(
                    !rig.sent().contains(&after),
                    "the post-release frame was dropped"
                );
                assert_eq!(rig.server.input_ended_calls(), 1);
                rig.finals("through the cutoff").await;
                assert_eq!(
                    finished(task).await,
                    CaptureOutcome::Failed {
                        error: CaptureError::Audio(AudioError::DeviceLost),
                        recoverable_text: Some("through the cutoff".to_owned()),
                    }
                );
            })
            .await;
    }
}

#[tokio::test(start_paused = true)]
async fn an_interrupted_capture_never_takes_an_armed_ending() {
    for (words, kept) in [
        ("Hello submit", "Hello submit and more"),
        ("open example.com", "open example.com and more"),
    ] {
        LocalSet::new()
            .run_until(async {
                let (mut rig, engine, frames) = Rig::new("{}");
                let task = capture_task(engine, frames);
                rig.open().await;
                rig.feed_until(1000, Kind::Quiet).await;
                rig.finals(words).await;
                rig.at(1040).await;
                rig.feed.fail(AudioError::DeviceLost);
                settle().await;
                rig.finals("and more").await;
                assert_eq!(
                    finished(task).await,
                    CaptureOutcome::Failed {
                        error: CaptureError::Audio(AudioError::DeviceLost),
                        recoverable_text: Some(kept.to_owned()),
                    },
                    "{words}: the armed ending is kept as words, never sent"
                );
                assert!(
                    rig.started(Cue::Accepted).is_empty(),
                    "{words}: no ending cue from a failed capture"
                );
                assert_eq!(rig.server.calls().last(), Some(&FakeCall::Cancel));
            })
            .await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_failed_capture_treats_an_ending_in_an_in_flight_final_as_words() {
    for simultaneous in [false, true] {
        LocalSet::new()
            .run_until(async {
                let (mut rig, engine, frames) = Rig::new("{}");
                rig.server.behind(true);
                let task = capture_task(engine, frames);
                rig.open().await;
                rig.feed_until(1000, Kind::Voice).await;
                rig.feed.send(quiet(901));
                rig.feed.fail(AudioError::DeviceLost);
                if !simultaneous {
                    settle().await;
                }
                rig.finals("Hello submit").await;
                assert!(
                    !matches!(rig.state(), EngineState::PendingEnding { .. }),
                    "the interrupt must not present a Submit preview (simultaneous={simultaneous})"
                );
                rig.server.behind(false);
                rig.finals("and more").await;
                assert_eq!(
                    finished(task).await,
                    CaptureOutcome::Failed {
                        error: CaptureError::Audio(AudioError::DeviceLost),
                        recoverable_text: Some("Hello submit and more".to_owned()),
                    }
                );
            })
            .await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_capture_fails_when_the_microphone_gives_no_audio_for_three_seconds() {
    LocalSet::new()
        .run_until(async {
            // Unplugged mid-capture: the last frame arrived at 960.
            let (mut rig, engine, frames) = Rig::new("{}");
            let task = capture_task(engine, frames);
            rig.open().await;
            rig.feed_until(1000, Kind::Quiet).await;
            rig.finals("Hello world").await;
            rig.at(3959).await;
            assert!(!task.is_finished(), "2999 ms without audio");
            rig.at(3960).await;
            assert_eq!(rig.started(Cue::Error), [3960]);
            assert_eq!(
                finished(task).await,
                CaptureOutcome::Failed {
                    error: CaptureError::MicStopped,
                    recoverable_text: Some("Hello world".to_owned())
                }
            );

            // A gap just under the limit, then audio again, is only a pause.
            let (mut rig, engine, frames) = Rig::new("{}");
            let task = capture_task(engine, frames);
            rig.open().await;
            rig.feed_until(1000, Kind::Quiet).await;
            rig.at(3859).await;
            rig.feed.send(quiet(1));
            rig.feed_until(8000, Kind::Quiet).await;
            assert!(!task.is_finished());
            rig.handle.cancel();
            assert_eq!(
                finished(task).await,
                CaptureOutcome::Cancelled { dictated: None }
            );

            // Cues mute the microphone, so the limit starts when the cue ends.
            let (mut rig, engine, frames) = Rig::new("{}");
            rig.cues.set_length(Cue::Cancelled, ms(5000));
            let task = capture_task(engine, frames);
            rig.open().await;
            rig.feed_until(1000, Kind::Quiet).await;
            rig.finals("Hello submit").await;
            rig.at(1100).await;
            rig.finals("and more").await;
            assert_eq!(rig.started(Cue::Cancelled), [1100]);
            rig.at(6099).await;
            assert!(!task.is_finished(), "the cue is still playing");
            rig.at(9099).await;
            assert!(!task.is_finished(), "3 s after the cue ended is not yet");
            rig.at(9100).await;
            assert_eq!(
                finished(task).await,
                CaptureOutcome::Failed {
                    error: CaptureError::MicStopped,
                    recoverable_text: Some("Hello submit and more".to_owned())
                }
            );
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_capture_without_words_for_a_minute_ends_and_keeps_its_text() {
    for (name, config, listener, message) in [
        (
            "Nemotron",
            "{}",
            EndingListener::Other,
            "Didn't hear an ending for 1 minute.",
        ),
        (
            "Parakeet",
            r#"{"stt": {"entries": [{"kind": "on_device", "id": "d", "name": "Device", "active": true, "model": "parakeet_tdt_v3"}]}}"#,
            EndingListener::Parakeet,
            "Didn't hear an ending for 1 minute. Parakeet may miss an English ending after other languages; add one in your language in Settings → Paste & actions → Ending phrases.",
        ),
    ] {
        LocalSet::new()
            .run_until(async {
                let (mut rig, engine, frames) = Rig::new(config);
                let task = capture_task(engine, frames);
                rig.open().await;
                rig.feed_until(1000, Kind::Quiet).await;
                rig.finals("Hello world").await;
                rig.feed_until(40_000, Kind::Quiet).await;
                rig.partial("more").await;
                rig.feed_until(70_000, Kind::Quiet).await;
                rig.partial("[noise]").await;
                rig.feed_until(90_000, Kind::Quiet).await;
                rig.partial("uh").await;
                rig.feed_until(99_960, Kind::Quiet).await;
                assert!(
                    !task.is_finished(),
                    "{name}: words at 40 s restart the minute; noise does not"
                );
                rig.feed_until(100_080, Kind::Quiet).await;
                let error = CaptureError::NoEnding {
                    idle: Duration::from_secs(60),
                    listener,
                };
                assert_eq!(error.to_string(), message, "{name}");
                assert_eq!(
                    finished(task).await,
                    CaptureOutcome::Failed {
                        error,
                        recoverable_text: Some("Hello world".to_owned())
                    },
                    "{name}"
                );
            })
            .await;
    }
}

#[tokio::test(start_paused = true)]
async fn cancelling_works_while_the_recognizer_has_stopped_taking_audio() {
    LocalSet::new()
        .run_until(async {
            for (name, in_backlog) in [("a live frame", false), ("the startup backlog", true)] {
                let (mut rig, engine, frames) = Rig::new("{}");
                let task = capture_task(engine, frames);
                if in_backlog {
                    rig.server.stall_sends();
                    rig.wake_word().await;
                    rig.at(230).await;
                    rig.feed.send(quiet(5));
                    settle().await;
                    rig.server.ready();
                    settle().await;
                } else {
                    rig.open().await;
                    rig.feed_until(400, Kind::Quiet).await;
                    rig.server.stall_sends();
                    rig.feed_until(480, Kind::Quiet).await;
                }
                assert!(!task.is_finished(), "{name}: the send is stuck");
                rig.handle.cancel();
                settle().await;
                assert!(
                    task.is_finished(),
                    "{name}: cancel is not waiting for the send"
                );
                assert_eq!(
                    finished(task).await,
                    CaptureOutcome::Cancelled { dictated: None },
                    "{name}"
                );
                assert_eq!(rig.server.calls().last(), Some(&FakeCall::Cancel), "{name}");
                assert!(rig.gate.is_enabled(), "{name}");
            }
        })
        .await;
}
