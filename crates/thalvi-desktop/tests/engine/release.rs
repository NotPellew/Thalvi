//! Buffered uploads and their previews, releases waiting for the final, and the end cue.

use thalvi_desktop::audio::AudioError;
use thalvi_desktop::capture::CaptureRoute;
use thalvi_desktop::cues::Cue;
use thalvi_desktop::engine::fakes::CueLog;
use thalvi_desktop::engine::{CaptureError, EngineState, ListenError, WakeTrigger};
use thalvi_desktop::metrics::Recorder;
use thalvi_desktop::recognizer::{FakeCall, RecognizerError};
use tokio::task::LocalSet;

use super::*;

#[tokio::test(start_paused = true)]
async fn previews_from_a_buffering_recognizer_are_shown_but_never_paste_end_or_cancel_a_capture() {
    // (a hold, what the previews say, the final, the route, the text, the pause after the final)
    let cases = [
        (
            true,
            ["draft words send that", "draft never mind"],
            "draft words",
            CaptureRoute::Paste,
            "draft words",
            0,
        ),
        (
            false,
            ["draft words send that", "draft never mind"],
            "draft words paste that",
            CaptureRoute::Paste,
            "draft words",
            0,
        ),
        (
            false,
            ["Run tests submit", "never mind"],
            "Run tests submit",
            CaptureRoute::Submit,
            "Run tests",
            2500,
        ),
        (
            false,
            ["open google.com", "never mind"],
            "open google.com",
            CaptureRoute::Task,
            "open google.com",
            1700,
        ),
    ];
    LocalSet::new()
        .run_until(async {
            for (hold, previews, last, route, text, pause) in cases {
                let label = format!("hold {hold}, {route:?}");
                let (mut rig, engine, frames) =
                    Rig::new(r#"{"ending_pause":{"paste":1.0,"submit":2.5,"task":1.7}}"#);
                rig.server.buffer_audio();
                let task = if hold {
                    hold_task(engine, frames)
                } else {
                    capture_task(engine, frames)
                };
                if hold {
                    rig.hold().await;
                } else {
                    rig.open().await;
                }
                rig.feed_until(1200, Kind::Voice).await;
                rig.show_display_only_upload_previews(previews).await;
                assert!(!task.is_finished(), "{label}: no preview ended the capture");
                assert!(!rig.server.calls().contains(&FakeCall::FinishAudio));

                if hold {
                    rig.release(1400).await;
                } else {
                    rig.feed_until(3500, Kind::Quiet).await;
                }
                assert!(
                    matches!(rig.state(), EngineState::TranscribingLive { .. }),
                    "{label}: {:?}",
                    rig.state()
                );
                let final_at = rig.now();
                rig.finals(last).await;
                if pause > 0 {
                    // High risk: #880
                    assert!(!task.is_finished(), "{label}: still open after the final");
                    if route == CaptureRoute::Submit {
                        rig.confirm_submit(text).await;
                    } else {
                        assert_eq!(rig.state(), pending_task(text, false));
                    }
                    rig.close_upload_during_countdown(route).await;
                    rig.feed_until(final_at + pause - 1, Kind::Quiet).await;
                    assert!(
                        !task.is_finished(),
                        "{label}: still open before the deadline"
                    );
                    assert!(rig.started(Cue::Accepted).is_empty(), "{label}");
                    rig.assert_pending_route(route);
                    rig.at(final_at + pause).await;
                }
                assert_eq!(
                    rig.started(Cue::Accepted),
                    [final_at + pause],
                    "{label}: the ending plays at the deadline"
                );
                assert_eq!(finished(task).await, accepted(route, text), "{label}");
                let finishes = rig
                    .server
                    .calls()
                    .iter()
                    .filter(|call| matches!(call, FakeCall::FinishAudio))
                    .count();
                assert_eq!(finishes, 1, "{label}");
            }
        })
        .await;
}

impl Rig {
    async fn close_upload_during_countdown(&self, route: CaptureRoute) {
        self.server
            .emit(Err(RecognizerError::said("upload channel closed")));
        settle().await;
        self.assert_pending_route(route);
    }

    fn assert_pending_route(&self, route: CaptureRoute) {
        let state = self.state();
        assert!(
            matches!(&state, EngineState::PendingEnding { route: waiting, .. } if *waiting == route),
            "expected pending {route:?}, got {state:?}"
        );
    }

    async fn show_display_only_upload_previews(&self, previews: [&str; 2]) {
        for preview in previews {
            self.partial(preview).await;
            assert_eq!(
                self.state(),
                EngineState::Capturing {
                    committed: String::new(),
                    partial: Some(preview.to_owned()),
                    notice: None
                },
                "the overlay shows the preview"
            );
        }
        for cue in [Cue::Provisional, Cue::Cancelled, Cue::Accepted, Cue::Error] {
            assert!(self.started(cue).is_empty(), "{cue:?} played");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_settled_upload_waits_for_local_speech_to_leave_before_the_submit_pause_commits() {
    // High risk: #880
    LocalSet::new()
        .run_until(async {
            let (mut rig, engine, frames) =
                Rig::new(r#"{"ending_pause":{"paste":1.0,"submit":1.5}}"#);
            rig.server.buffer_audio();
            // A short upload timeout that would fire during the pause unless the final settles it.
            rig.server.final_wait(ms(100));
            let task = capture_task(engine, frames);
            rig.open().await;
            rig.feed_until(1200, Kind::Voice).await;
            let mut at = 1200;
            while !rig.server.calls().contains(&FakeCall::FinishAudio) {
                at += FRAME_MS;
                rig.feed_until(at, Kind::Quiet).await;
                assert!(at < 6_000, "the buffered capture never uploaded");
            }
            let final_at = rig.now();
            rig.finals("Hello submit").await;
            assert!(!task.is_finished(), "the final does not send the submit");
            rig.confirm_submit("Hello").await;
            let sent = rig.sent();
            assert!(
                matches!(
                    rig.state(),
                    EngineState::PendingEnding {
                        route: CaptureRoute::Submit,
                        waiting_for_quiet: false,
                        ..
                    }
                ),
                "the confirmation is counting"
            );

            rig.feed_until(final_at + 400, Kind::Voice).await;
            assert_eq!(rig.sent(), sent, "no audio is sent after finish_audio");
            assert!(
                matches!(
                    rig.state(),
                    EngineState::PendingEnding {
                        route: CaptureRoute::Submit,
                        text,
                        waiting_for_quiet: true,
                        ..
                    } if text == "Hello"
                ),
                "local speech pauses the confirmation"
            );
            assert_eq!(rig.started(Cue::Cancelled).len(), 0);

            rig.feed_until(final_at + 900, Kind::Quiet).await;
            assert!(
                !task.is_finished(),
                "the pause has not run since quiet returned"
            );
            assert!(
                matches!(
                    rig.state(),
                    EngineState::PendingEnding {
                        route: CaptureRoute::Submit,
                        waiting_for_quiet: false,
                        ..
                    }
                ),
                "quiet resumes the countdown"
            );
            rig.feed_until(final_at + 900 + 1500 + 80, Kind::Quiet)
                .await;
            assert_eq!(
                finished(task).await,
                accepted(CaptureRoute::Submit, "Hello")
            );
            assert_eq!(rig.started(Cue::Cancelled).len(), 0);
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_released_buffered_hold_waits_as_long_as_its_recognizer_needs_for_the_final() {
    let too_long = CaptureError::Recognizer(RecognizerError::said(
        "The speech server took too long to transcribe this capture. Nothing was delivered.",
    ));
    let cases = [
        (
            30_000,
            15_000,
            accepted(CaptureRoute::Paste, "slow but in time"),
        ),
        (30_000, 30_001, failed(too_long.clone())),
        (11_000, 11_001, failed(too_long)),
    ];
    for (wait, arrives_after, outcome) in cases {
        LocalSet::new()
            .run_until(async {
                let (mut rig, engine, frames) = Rig::new("{}");
                rig.server.buffer_audio();
                rig.server.final_wait(ms(wait));
                let task = hold_task(engine, frames);
                rig.hold().await;
                rig.feed_until(2_000, Kind::Voice).await;
                rig.release(2_100).await;
                rig.at(2_100 + arrives_after).await;
                rig.finals("slow but in time").await;
                assert_eq!(
                    finished(task).await,
                    outcome,
                    "wait {wait} ms, final after {arrives_after} ms"
                );
            })
            .await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_buffered_upload_near_the_capture_limit_is_not_cut_off_by_the_limit() {
    LocalSet::new()
        .run_until(async {
            // A 60 s capture limit; the hold is released at 55 s, five seconds before it.
            let (mut rig, engine, frames) = Rig::new(r#"{"capture_limits": {"max": 60}}"#);
            rig.server.buffer_audio();
            // The final may take 30 s; the tail bounds the wait at 85.1 s.
            rig.server.final_wait(ms(30_000));
            let task = hold_task(engine, frames);
            rig.hold().await;
            rig.feed_until(2_000, Kind::Voice).await;
            // Keep the microphone alive with quiet frames up to near the 60 s limit
            // (which counts from CAPTURE_OPENS = 230 ms).
            rig.feed_until(55_000, Kind::Quiet).await;
            rig.release(55_100).await;
            // The final arrives 15 s after the release, past the 60 s limit.
            rig.at(55_100 + 15_000).await;
            rig.finals("slow but in time").await;
            assert_eq!(
                finished(task).await,
                accepted(CaptureRoute::Paste, "slow but in time"),
                "the upload's own final wait bounds it, not the capture limit"
            );
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_release_skips_silence_when_the_session_flushes_on_end() {
    LocalSet::new()
        .run_until(async {
            let (mut rig, engine, frames) = Rig::new("{}");
            rig.server.flushes_on_end();
            let task = hold_task(engine, frames);
            rig.hold().await;
            rig.feed_until(500, Kind::Voice).await;
            let before = rig.sent();
            rig.release(700).await;
            assert_eq!(
                rig.sent(),
                before,
                "no synthetic silence frames reach a session that flushes on input_ended"
            );
            assert_eq!(rig.server.input_ended_calls(), 1);
            task.abort();
            let _ = task.await;
        })
        .await;
}
#[tokio::test(start_paused = true)]
async fn a_hold_release_returns_the_paste_before_the_accepted_cue_finishes() {
    LocalSet::new()
        .run_until(async {
            for cleanup in [false, true] {
                let (url, _asked, _feed) = chat(Chat::After(50, says!("hello world"))).await;
                let config = if cleanup {
                    cleaning(&url)
                } else {
                    "{}".to_owned()
                };
                let (mut rig, mut engine, mut frames) = Rig::new(&config);
                rig.cues.never_finishes(Cue::Accepted);
                rig.cues.mutes(&rig.gate);
                let task = tokio::task::spawn_local(async move {
                    assert_eq!(engine.listen(&mut frames).await.unwrap(), WakeTrigger::Key);
                    let outcome = engine.capture(&mut frames, None).await;
                    (outcome, engine)
                });
                rig.hold().await;
                rig.say(1000, Say::Partial("hello world")).await;
                rig.release(1200).await;
                rig.say(1250, Say::Final("hello world")).await;
                if cleanup {
                    rig.at(1300).await;
                }
                assert_eq!(rig.started(Cue::Accepted), [1250]);
                assert!(
                    task.is_finished(),
                    "paste is ready while the accepted cue still plays"
                );
                let (outcome, engine) = task.await.unwrap();
                assert_eq!(outcome, accepted(CaptureRoute::Paste, "hello world"));
                assert!(!rig.cue_log().iter().any(|(_, log)| matches!(
                    log,
                    CueLog::Finished(Cue::Accepted) | CueLog::Cut(Cue::Accepted)
                )));
                assert!(
                    !rig.gate.is_enabled(),
                    "the remaining cue still mutes input"
                );
                rig.handle.cancel();
                settle().await;
                tokio::time::timeout(ms(5_000), engine.finish())
                    .await
                    .expect("cancel stops the remaining cue instead of blocking the caller");
                assert!(
                    rig.gate.is_enabled(),
                    "input returns after the remaining cue stops"
                );
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_microphone_error_while_listening_does_not_cut_the_previous_accepted_cue() {
    LocalSet::new()
        .run_until(async {
            let (mut rig, mut engine, mut frames) = Rig::new("{}");
            rig.cues.set_length(Cue::Accepted, ms(1000));
            let task = tokio::task::spawn_local(async move {
                assert_eq!(engine.listen(&mut frames).await.unwrap(), WakeTrigger::Key);
                assert_eq!(
                    engine.capture(&mut frames, None).await,
                    accepted(CaptureRoute::Paste, "hello world")
                );
                let next = engine.listen(&mut frames).await;
                (engine, next)
            });
            rig.hold().await;
            rig.say(1000, Say::Partial("hello world")).await;
            rig.release(1200).await;
            rig.say(1250, Say::Final("hello world")).await;
            assert_eq!(rig.started(Cue::Accepted), [1250]);
            rig.feed.fail(AudioError::DeviceLost);
            let (engine, next) = finished(task).await;
            assert!(matches!(
                next,
                Err(ListenError::Audio(AudioError::DeviceLost))
            ));
            assert!(!rig.cue_log().contains(&(1250, CueLog::Cut(Cue::Accepted))));
            engine.finish().await;
            assert!(
                rig.cue_log()
                    .contains(&(2250, CueLog::Finished(Cue::Accepted)))
            );
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn the_next_hold_cuts_the_old_end_cue_and_hears_words_from_the_press() {
    use std::future::{Future, poll_fn};
    use std::task::Poll;

    LocalSet::new()
        .run_until(async {
            let dir = record_dir("consecutive-holds");
            let recorder = Recorder::in_dir(METRICS_ONLY, &dir).unwrap();
            let (mut rig, mut engine, mut frames) = Rig::recording("{}", recorder);
            rig.cues.mutes(&rig.gate);
            rig.cues.set_length(Cue::Accepted, ms(10_000));
            let task = tokio::task::spawn_local(async move {
                assert_eq!(engine.listen(&mut frames).await.unwrap(), WakeTrigger::Key);
                let outcome = engine.capture(&mut frames, None).await;
                (outcome, engine, frames)
            });
            rig.hold().await;
            rig.say(1000, Say::Partial("first words")).await;
            rig.release(1200).await;
            rig.say(1250, Say::Final("first words")).await;
            assert!(task.is_finished(), "the first final completes the hold");
            let (outcome, mut engine, mut frames) = finished(task).await;
            assert_eq!(outcome, accepted(CaptureRoute::Paste, "first words"));
            assert!(
                !rig.gate.is_enabled(),
                "the first ending cue is still playing"
            );

            rig.server.connect_again();
            rig.at(1300).await;
            {
                let listen = engine.listen(&mut frames);
                tokio::pin!(listen);
                poll_fn(|cx| {
                    assert!(listen.as_mut().poll(cx).is_pending());
                    rig.key.set(true);
                    assert!(listen.as_mut().poll(cx).is_pending());
                    Poll::Ready(())
                })
                .await;
                settle().await;
                // A frame can arrive after the cut cue opens the gate and before listen returns.
                assert!(rig.gate.is_enabled());
                rig.feed.send(quiet(54));
                assert_eq!(listen.await.unwrap(), WakeTrigger::Key);
            }
            let task = tokio::task::spawn_local(async move {
                let outcome = engine.capture(&mut frames, None).await;
                (outcome, engine)
            });
            rig.server.ready();
            settle().await;
            assert!(
                rig.gate.is_enabled(),
                "the next hold hears from the press while the old end cue is cut: {:?}, {:?}",
                rig.state(),
                rig.cue_log()
            );
            assert!(rig.cue_log().contains(&(1300, CueLog::Cut(Cue::Accepted))));
            assert_eq!(
                rig.started(Cue::Wake),
                [0, 1300],
                "the new start cue does not wait behind the old end cue"
            );
            rig.at(1350).await;
            rig.feed.send(quiet(55));
            settle().await;
            rig.at(1530).await;
            let sent = tags(&rig.sent());
            assert!(sent.contains(&54), "the hold handoff keeps its first frame");
            assert!(
                sent.contains(&55),
                "words over the second start cue reach recognition"
            );
            rig.say(1600, Say::Partial("second words")).await;
            rig.release(1800).await;
            rig.say(1850, Say::Final("second words")).await;
            assert!(task.is_finished(), "the second final completes the hold");
            let (outcome, engine) = finished(task).await;
            assert_eq!(outcome, accepted(CaptureRoute::Paste, "second words"));
            rig.handle.cancel();
            settle().await;
            engine.finish().await;
            let rows = read_lines(&dir.join("metrics.jsonl"));
            let mut holds = rows.rsplit(|row| row["event"] == "desktop_hold_start");
            let rows = holds.nth(1).expect("the first hold has metrics");
            assert!(
                rows.iter().any(|row| row["event"] == "desktop_end_cue"
                    && row["cue"] == "accepted"
                    && row["outcome"] == "cancelled"),
                "cutting the old cue keeps its cancellation metric"
            );
            let cut = rows
                .iter()
                .find(|row| row["event"] == "desktop_end_cue" && row["outcome"] == "cancelled")
                .unwrap();
            assert_eq!(
                cut["start_ms"], 25.0,
                "cutting a sounding cue keeps its first-sample timing"
            );
            assert_eq!(cut["output_ms"], 15.0);
            assert_eq!(cut["audible_ms"], 40.0);
        })
        .await;
}
